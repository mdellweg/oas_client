use crate::oas;
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug)]
pub struct OasSpec {
    pub(crate) openapi: oas::OpenApi,
    pub(crate) operations: HashMap<String, (oas::Method, String)>,
}

impl OasSpec {
    pub fn try_new(raw_spec: &str) -> Result<Self> {
        let openapi: oas::OpenApi = serde_json::from_str(raw_spec)?;
        let mut operations = HashMap::new();
        if let Some(ref paths) = openapi.paths {
            for (path, path_item) in paths {
                for (method, operation) in &path_item.operations {
                    if let Some(operation_id) = &operation.operation_id {
                        operations.insert(operation_id.clone(), (method.clone(), path.clone()));
                    }
                }
            }
        }
        Ok(Self {
            openapi,
            operations,
        })
    }

    pub fn request<'a>(&'a self, operation_id: &str) -> RequestBuilder<'a> {
        RequestBuilder {
            spec: self,
            operation_id: Some(operation_id.to_owned()),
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
    ) -> RequestBuilder<'a> {
        RequestBuilder {
            spec: self,
            operation_id: None,
            method: Some(method),
            path: Some(path.to_owned()),
            parameters: HashMap::new(),
            body: None,
        }
    }
}

pub struct RequestBuilder<'a> {
    spec: &'a OasSpec,
    operation_id: Option<String>,
    method: Option<oas::Method>,
    path: Option<String>,
    parameters: HashMap<String, Value>,
    body: Option<Value>,
}

impl<'a> RequestBuilder<'a> {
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
    pub fn build(mut self) -> Result<Request> {
        let method: oas::Method;
        let mut path: String;
        let parsed_spec = self.spec;
        if let Some(operation_id) = &self.operation_id {
            if let Some((found_method, found_path)) = parsed_spec.operations.get(operation_id) {
                method = found_method.clone();
                path = found_path.to_string();
            } else {
                bail!("Operation Id unknown.");
            }
        } else {
            method = self.method.ok_or(anyhow!("Method not provided"))?;
            path = self.path.ok_or(anyhow!("Path not provided."))?;
        }
        let operation = &parsed_spec
            .openapi
            .paths
            .as_ref()
            .unwrap()
            .get(&path)
            .ok_or(anyhow!("Path unknown."))?
            .operations
            .get(&method)
            .ok_or(anyhow!("Method unknown."))?;

        if let Some(parameters) = operation.parameters.as_ref() {
            for parameter in parameters {
                if let Some(value) = self.parameters.remove(&parameter.name) {
                    if let Some(schema) = parameter.schema.as_ref() {
                        let validator = jsonschema::options().offline().build(schema)?;
                        if !validator.is_valid(&value) {
                            // TODO validator.validate would be nicer, but the Errors have a
                            // demanding lifetime.
                            bail!("Validating the body failed.");
                        }
                    }
                    match parameter.location {
                        oas::ParameterLocation::Path => {
                            let marker = "{".to_string() + &parameter.name + "}";
                            path = path.replace(&marker, &value.to_string());
                        }
                        _ => todo!(),
                    }
                } else {
                    if parameter.is_required() {
                        bail!("Required parameter '{}' missing.", parameter.name);
                    }
                }
            }
        }
        if !self.parameters.is_empty() {
            bail!("Unexpected parameters specified.");
        }
        if let Some(request_body) = operation.request_body.as_ref() {
            if let Some(body) = &self.body {
                if let Some(media_type) = request_body.content.get("application/json") {
                    if let Some(schema) = media_type.schema.as_ref() {
                        let validator = jsonschema::options().offline().build(schema)?;
                        if !validator.is_valid(body) {
                            // TODO validator.validate would be nicer, but the Errors have a
                            // demanding lifetime.
                            bail!("Validating the body failed.");
                        }
                    }
                } else {
                    bail!("No suitable content-type found.");
                }
            } else {
                if request_body.required.unwrap_or(false) {
                    bail!("Required request body is missing.")
                }
            }
        } else {
            if self.body.is_some() {
                bail!("No body expected.");
            }
        }
        Ok(Request {
            method,
            path,
            body: self.body,
        })
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: oas::Method,
    pub path: String,
    pub body: Option<Value>,
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Option<Value>,
}

#[cfg(test)]
mod test {
    use super::*;

    const MOCK_API: &'static str = include_str!("../../../assets/mock_api.json");

    #[test]
    fn spec_builds_successfully_from_docs() {
        let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");
        assert_eq!(
            *spec.operations.get("hello").unwrap(),
            (oas::Method::Get, "api/v1/hello/".to_string())
        );
    }

    mod request_builder {
        use serde_json::json;

        use super::*;

        #[test]
        fn derives_method_and_path_from_opertion_id() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("hello");

            assert_eq!(request.operation_id.as_ref().unwrap(), "hello");
            assert!(request.method.is_none());
            assert!(request.path.is_none());

            let request = request.build().expect("request validates");
            assert_eq!(request.method, oas::Method::Get);
            assert_eq!(request.path, "api/v1/hello/");
        }

        #[test]
        fn builds_request_from_method_and_path() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request_from_method_path(oas::Method::Get, "api/v1/hello/");

            assert!(request.operation_id.is_none());
            assert_eq!(request.method.as_ref().unwrap(), &oas::Method::Get);
            assert_eq!(request.path.as_ref().unwrap(), "api/v1/hello/");

            let request = request.build().expect("request validates");
            assert_eq!(request.method, oas::Method::Get);
            assert_eq!(request.path, "api/v1/hello/");
        }

        #[test]
        fn errors_on_unknown_operation_id() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("heyhey");

            assert_eq!(request.operation_id.as_ref().unwrap(), "heyhey");
            request.build().expect_err("build request fails");
        }

        #[test]
        fn errors_on_unknown_method() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request_from_method_path(oas::Method::Trace, "api/v1/hello/");

            assert!(request.operation_id.is_none());
            assert_eq!(request.method.as_ref().unwrap(), &oas::Method::Trace);
            assert_eq!(request.path.as_ref().unwrap(), "api/v1/hello/");

            request.build().expect_err("build request fails");
        }

        #[test]
        fn errors_on_unknown_path() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request_from_method_path(oas::Method::Get, "api/v999/hello/");

            assert!(request.operation_id.is_none());
            assert_eq!(request.method.as_ref().unwrap(), &oas::Method::Get);
            assert_eq!(request.path.as_ref().unwrap(), "api/v999/hello/");

            request.build().expect_err("build request fails");
        }

        #[test]
        fn errors_on_unexpected_body() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec
                .request("hello")
                .body(serde_json::json!({"name": "Alice"}));

            assert_eq!(request.operation_id.as_ref().unwrap(), "hello");
            request.build().expect_err("build request fails");
        }

        #[test]
        fn goodbye_has_method_delete() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("goodbye");

            assert_eq!(request.operation_id.as_ref().unwrap(), "goodbye");
            assert!(request.method.is_none());
            assert!(request.path.is_none());

            let request = request.build().expect("request validates");
            assert_eq!(request.method, oas::Method::Delete);
            assert_eq!(request.path, "api/v1/hello/");
        }

        #[test]
        fn greet_accepts_a_body() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("greet").body(json!({"name": "Alice"}));

            assert_eq!(request.operation_id.as_ref().unwrap(), "greet");
            assert!(request.method.is_none());
            assert!(request.path.is_none());
            assert!(request.body.is_some());

            let request = request.build().expect("request validates");
            assert_eq!(request.method, oas::Method::Post);
            assert_eq!(request.path, "api/v1/hello/");
            assert_eq!(request.body, Some(json!({"name": "Alice"})));
        }

        #[test]
        fn greet_fails_for_missing_body() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("greet");

            assert_eq!(request.operation_id.as_ref().unwrap(), "greet");
            assert!(request.method.is_none());
            assert!(request.path.is_none());
            assert!(request.body.is_none());

            request.build().expect_err("request is invalid");
        }

        #[test]
        fn greet_fails_for_invalid_body() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("greet").body(json!({"firstname": "Alice"}));

            assert_eq!(request.operation_id.as_ref().unwrap(), "greet");
            assert!(request.method.is_none());
            assert!(request.path.is_none());
            assert!(request.body.is_some());

            request.build().expect_err("request is invalid");
        }

        #[test]
        fn list_user_uses_path_parameter() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("show_user").parameter("id", 42.into());
            let request = request.build().expect("request is valid");
            assert_eq!(request.path, "api/v1/user/42/");
        }

        #[test]
        fn list_user_errors_on_excess_parameter() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec
                .request("show_user")
                .parameter("id", 42.into())
                .parameter("wtf", "wtf".into());
            request.build().expect_err("request is invalid");
        }

        #[test]
        fn list_user_errors_on_wrong_type_parameter() {
            let spec = OasSpec::try_new(MOCK_API).expect("parsing spec");

            let request = spec.request("show_user").parameter("id", "alice".into());
            request.build().expect_err("request is invalid");
        }
    }
}
