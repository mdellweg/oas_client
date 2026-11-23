mod oas;
mod spec;

pub use crate::spec::{OasSpec, Request, Response};
use anyhow::{Result, anyhow};
use log::{debug, info};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;
use tokio::sync::Semaphore;

pub struct OasClient {
    base_url: String,
    doc_href: Option<String>,
    client: reqwest::Client,
    // Redesign so that the spec is always a given in the client.
    parsed_spec: OnceLock<OasSpec>,
    spec_semaphore: Semaphore,
}

impl OasClient {
    pub fn new(base_url: &str, doc_href: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
            doc_href: Some(doc_href.to_owned()),
            client: reqwest::Client::new(),
            parsed_spec: OnceLock::new(),
            spec_semaphore: Semaphore::new(1),
        }
    }

    pub fn from_docs(base_url: &str, api_docs: &str) -> Result<Self> {
        let parsed_spec = OnceLock::new();
        parsed_spec.set(OasSpec::try_new(api_docs)?).unwrap();
        Ok(Self {
            base_url: base_url.to_owned(),
            doc_href: None,
            client: reqwest::Client::new(),
            parsed_spec,
            spec_semaphore: Semaphore::new(1),
        })
    }

    pub async fn from_doc_href(base_url: &str, doc_href: &str) -> Result<Self> {
        let client = reqwest::Client::new();
        let url = base_url.to_string() + doc_href;
        let response = client.get(url).send().await?.error_for_status()?;
        let api_docs = response.text().await?;
        let parsed_spec = OnceLock::new();
        parsed_spec.set(OasSpec::try_new(&api_docs)?).unwrap();
        Ok(Self {
            base_url: base_url.to_owned(),
            doc_href: Some(doc_href.to_owned()),
            client,
            parsed_spec,
            spec_semaphore: Semaphore::new(1),
        })
    }

    async fn fetch_raw_spec(&self) -> Result<String> {
        let url = &(self.base_url.clone() + self.doc_href.as_ref().unwrap());
        let response = self.client.get(url).send().await?.error_for_status()?;
        Ok(response.text().await?)
    }

    async fn parsed_spec(&self) -> Result<&OasSpec> {
        match self.parsed_spec.get() {
            Some(spec) => Ok(spec),
            None => {
                debug!("Fetch openapi spec from server.");
                let _lock = self.spec_semaphore.acquire().await.unwrap();
                let spec = OasSpec::try_new(&self.fetch_raw_spec().await?)?;
                self.parsed_spec.set(spec).unwrap();
                Ok(self.parsed_spec.get().unwrap())
            }
        }
    }

    pub fn request<'a>(&'a self, operation_id: &str) -> ClientRequestBuilder<'a> {
        ClientRequestBuilder {
            client: self,
            operation_id: Some(operation_id.to_string()),
            method: None,
            path: None,
            parameters: HashMap::new(),
            body: None,
        }
    }

    pub fn request_from_method_path<'a>(
        &'a self,
        method: oas::Method,
        path: &str,
    ) -> ClientRequestBuilder<'a> {
        ClientRequestBuilder {
            client: self,
            operation_id: None,
            method: Some(method),
            path: Some(path.to_owned()),
            parameters: HashMap::new(),
            body: None,
        }
    }
}

pub struct ClientRequestBuilder<'a> {
    client: &'a OasClient,
    operation_id: Option<String>,
    method: Option<oas::Method>,
    path: Option<String>,
    parameters: HashMap<String, Value>,
    body: Option<Value>,
}

impl<'a> ClientRequestBuilder<'a> {
    /// Set body to be built into the request.
    pub fn body(mut self, value: Value) -> Self {
        self.body = Some(value);
        self
    }

    /// Add a parameter to the request.
    pub fn parameter(mut self, name: &str, value: Value) -> Self {
        self.parameters.insert(name.to_owned(), value);
        self
    }

    /// Build request according to the OAS spec.
    pub async fn build(self) -> Result<ClientRequest<'a>> {
        let parsed_spec = self.client.parsed_spec().await?;

        let mut request_builder: spec::RequestBuilder =
            if let Some(operation_id) = &self.operation_id {
                info!("Operation ID: '{}'", operation_id);
                parsed_spec.request(operation_id)
            } else {
                let method = self.method.ok_or(anyhow!("Method not provided"))?;
                let path = self.path.ok_or(anyhow!("Path not provided."))?;
                parsed_spec.request_from_method_path(method, &path)
            };

        for parameter in self.parameters {
            request_builder = request_builder.parameter(&parameter.0, parameter.1);
        }
        if let Some(body) = self.body {
            request_builder = request_builder.body(body);
        }
        let request = request_builder.build()?;

        Ok(ClientRequest {
            client: self.client,
            request: request,
        })
    }
}

pub struct ClientRequest<'a> {
    client: &'a OasClient,
    request: Request,
}

impl<'a> std::fmt::Debug for ClientRequest<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientRequest")
            .field("method", &self.request.method)
            .field("path", &self.request.path)
            .field("body", &self.request.body)
            .finish()
    }
}

impl<'a> ClientRequest<'a> {
    pub async fn send(self) -> Result<Response> {
        let url = self.client.base_url.clone() + &self.request.path;
        let method: reqwest::Method = self.request.method.into();
        info!("Request: {} {}", method, url);
        let mut request = self.client.client.request(method, url);
        if let Some(body) = self.request.body {
            request = request.json(&body);
        }

        let result = request.send().await?;
        info!("Response: {}", result.status());
        let result = result.error_for_status()?;
        Ok(Response {
            status: result.status().into(),
            body: result.json().await.ok(),
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use httpmock::{Method, MockServer};
    use serde_json::json;

    const MOCK_API: &'static str = include_str!("../../../assets/mock_api.json");

    fn mock_server() -> MockServer {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(Method::GET).path("/docs/api.json");
            then.status(200).body(MOCK_API);
        });
        server.mock(|when, then| {
            when.method(Method::GET).path("/api/v1/hello/");
            then.status(200).body(r#"{"msg": "Hello, World!"}"#);
        });
        server.mock(|when, then| {
            when.method(Method::DELETE).path("/api/v1/hello/");
            then.status(204);
        });
        server.mock(|when, then| {
            when.method(Method::POST)
                .path("/api/v1/hello/")
                .json_body(json!({"name": "Alice"}));
            then.status(201)
                .json_body_obj(&json!({"msg": "Hello, Alice!"}));
        });
        server.mock(|when, then| {
            when.method(Method::GET).path("/api/v1/user/42/");
            then.status(200).json_body_obj(&json!({"name": "Alice"}));
        });
        server.mock(|when, then| {
            when.method(Method::GET).path("/broken-docs/api.json");
            then.status(200).json_body_obj(&json!({}));
        });
        server
    }

    fn mock_client() -> OasClient {
        let server = mock_server();
        OasClient::new(&server.url("/"), "docs/api.json")
    }

    mod request_builder {
        use super::*;

        #[tokio::test]
        async fn calls_hello_with_provided_api_doc() {
            let server = mock_server();
            let client = OasClient::from_docs(&server.url("/"), MOCK_API).expect("parse api spec");

            let request = client
                .request("hello")
                .build()
                .await
                .expect("request validates");
            let response = request.send().await.expect("request calls to server");

            assert_eq!(response.status, 200);
            assert_eq!(
                response.body.unwrap(),
                serde_json::json!({"msg": "Hello, World!"})
            );
        }

        #[tokio::test]
        async fn calls_hello() {
            let client = mock_client();

            let request = client
                .request("hello")
                .build()
                .await
                .expect("request validates");
            let response = request.send().await.expect("request calls to server");

            assert_eq!(response.status, 200);
            assert_eq!(
                response.body.unwrap(),
                serde_json::json!({"msg": "Hello, World!"})
            );
        }

        #[tokio::test]
        async fn calls_hello_from_method_path() {
            let client = mock_client();

            let request = client
                .request_from_method_path(oas::Method::Get, "api/v1/hello/")
                .build()
                .await
                .expect("request validates");
            let response = request.send().await.expect("request calls to server");

            assert_eq!(response.status, 200);
            assert_eq!(
                response.body.unwrap(),
                serde_json::json!({"msg": "Hello, World!"})
            );
        }

        #[tokio::test]
        async fn calls_goodbye() {
            let client = mock_client();

            let request = client
                .request("goodbye")
                .build()
                .await
                .expect("request validates");
            let response = request.send().await.expect("request calls to server");

            assert_eq!(response.status, 204);
            assert!(response.body.is_none());
        }

        #[tokio::test]
        async fn calls_greet() {
            let client = mock_client();

            let request = client
                .request("greet")
                .body(json!({"name": "Alice"}))
                .build()
                .await
                .expect("request validates");
            let response = request.send().await.expect("request calls to server");

            assert_eq!(response.status, 201);
            assert_eq!(
                response.body.unwrap(),
                serde_json::json!({"msg": "Hello, Alice!"})
            );
        }

        #[tokio::test]
        async fn list_user_uses_path_parameter() {
            let client = mock_client();

            let request = client
                .request("show_user")
                .parameter("id", 42.into())
                .build()
                .await
                .expect("request is valid");
            let response = request.send().await.expect("request calls to server");

            assert_eq!(response.status, 200);
            assert_eq!(response.body.unwrap(), serde_json::json!({"name": "Alice"}));
        }
    }
}
