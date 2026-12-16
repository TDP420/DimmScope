//! Blocking HTTP client for report upload.

use crate::{CloudError, CloudUploadResult};
use dimmscope_report::Report;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::Url;
use serde::Deserialize;
use std::time::{Duration, Instant};
use tracing::info;

/// Client configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudClientConfig {
    /// Base URL of the collector, e.g. `https://dimmscope.example.com/api`.
    pub server_url: String,
    /// Bearer token, if the server requires one.
    pub api_key: Option<String>,
    /// Organisation identifier sent as `X-DimmScope-Organization`.
    pub organization_id: Option<String>,
    /// Request timeout.
    pub timeout: Duration,
}

impl CloudClientConfig {
    /// A configuration for `server_url` with no credentials and a 30 s timeout.
    pub fn new(server_url: impl Into<String>) -> Self {
        Self {
            server_url: server_url.into(),
            api_key: None,
            organization_id: None,
            timeout: Duration::from_secs(30),
        }
    }
}

/// HTTP client for a DimmScope report collector.
#[derive(Debug)]
pub struct CloudClient {
    base: Url,
    config: CloudClientConfig,
    http: Client,
}

#[derive(Deserialize)]
struct UploadResponse {
    #[serde(default)]
    id: Option<String>,
}

fn is_local(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("localhost") | Some("127.0.0.1") | Some("[::1]") | Some("::1")
    )
}

impl CloudClient {
    /// Validate the configuration and build a client.
    pub fn new(config: CloudClientConfig) -> Result<Self, CloudError> {
        let raw = config.server_url.trim();
        if raw.is_empty() {
            return Err(CloudError::Config("server URL is required".into()));
        }
        let mut base = Url::parse(raw)
            .map_err(|e| CloudError::Config(format!("invalid server URL '{raw}': {e}")))?;
        match base.scheme() {
            "https" => {}
            "http" if is_local(&base) => {}
            "http" if config.api_key.is_none() => {}
            "http" => {
                return Err(CloudError::Config(
                    "refusing to send an API key over plain HTTP; use https://".into(),
                ))
            }
            other => {
                return Err(CloudError::Config(format!(
                    "unsupported URL scheme '{other}' (use https://)"
                )))
            }
        }
        // Make relative joins append to the base path.
        if !base.path().ends_with('/') {
            let p = format!("{}/", base.path());
            base.set_path(&p);
        }
        let http = Client::builder()
            .timeout(config.timeout)
            .user_agent(concat!("dimmscope/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| CloudError::Config(e.to_string()))?;
        Ok(Self { base, config, http })
    }

    /// The validated base URL.
    pub fn base_url(&self) -> &Url {
        &self.base
    }

    fn url(&self, path: &str) -> Result<Url, CloudError> {
        self.base
            .join(path)
            .map_err(|e| CloudError::Config(e.to_string()))
    }

    fn with_auth(&self, req: RequestBuilder) -> RequestBuilder {
        let mut req = req;
        if let Some(key) = &self.config.api_key {
            req = req.bearer_auth(key);
        }
        if let Some(org) = &self.config.organization_id {
            req = req.header("X-DimmScope-Organization", org);
        }
        req
    }

    fn check(resp: Response) -> Result<Response, CloudError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let code = status.as_u16();
        if code == 401 || code == 403 {
            return Err(CloudError::Authentication(code));
        }
        let mut body = resp.text().unwrap_or_default();
        body.truncate(500);
        Err(CloudError::Http { status: code, body })
    }

    /// Upload a report.
    pub fn upload_report(&self, report: &Report) -> Result<CloudUploadResult, CloudError> {
        let json =
            serde_json::to_string(report).map_err(|e| CloudError::Serialization(e.to_string()))?;
        self.post_report_json(json)
    }

    /// Upload a report that is already JSON (e.g. a file written by
    /// `dimmscope run --report json`). The text is validated first.
    pub fn upload_report_json(&self, json: &str) -> Result<CloudUploadResult, CloudError> {
        let _: Report = serde_json::from_str(json)
            .map_err(|e| CloudError::Serialization(format!("not a DimmScope JSON report: {e}")))?;
        self.post_report_json(json.to_string())
    }

    fn post_report_json(&self, json: String) -> Result<CloudUploadResult, CloudError> {
        let url = self.url("reports")?;
        info!(%url, "uploading report");
        let start = Instant::now();
        let resp = self
            .with_auth(self.http.post(url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(json)
            .send()
            .map_err(|e| CloudError::Network(e.to_string()))?;
        let resp = Self::check(resp)?;
        let status = resp.status().as_u16();
        let text = resp.text().unwrap_or_default();
        let upload_id = serde_json::from_str::<UploadResponse>(&text)
            .ok()
            .and_then(|r| r.id)
            .unwrap_or_default();
        Ok(CloudUploadResult {
            upload_id,
            status,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Fetch up to `limit` recent reports.
    pub fn get_history(&self, limit: usize) -> Result<Vec<Report>, CloudError> {
        let mut url = self.url("reports")?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        let resp = self
            .with_auth(self.http.get(url))
            .send()
            .map_err(|e| CloudError::Network(e.to_string()))?;
        Self::check(resp)?
            .json::<Vec<Report>>()
            .map_err(|e| CloudError::Serialization(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dimmscope_core::TestRunResult;
    use dimmscope_report::{HostInfo, RunSettings};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn report() -> Report {
        Report::new(
            HostInfo::default(),
            RunSettings::default(),
            vec![],
            TestRunResult::new(8),
        )
    }

    /// Serve exactly one HTTP request; returns (base url, captured request).
    fn one_shot_server(status: &'static str, body: String) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut req_body = vec![0u8; len];
            reader.read_exact(&mut req_body).unwrap();
            head.push_str(&String::from_utf8_lossy(&req_body));
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            tx.send(head).unwrap();
        });
        (format!("http://127.0.0.1:{}/api", addr.port()), rx)
    }

    #[test]
    fn upload_sends_json_with_auth_headers() {
        let (url, rx) = one_shot_server("201 Created", r#"{"id":"abc123"}"#.into());
        let client = CloudClient::new(CloudClientConfig {
            api_key: Some("secret-key".into()),
            organization_id: Some("org-7".into()),
            ..CloudClientConfig::new(url)
        })
        .unwrap();
        let r = client.upload_report(&report()).unwrap();
        assert_eq!(r.upload_id, "abc123");
        assert_eq!(r.status, 201);
        let req = rx.recv().unwrap();
        assert!(req.starts_with("POST /api/reports HTTP/1.1"), "{req}");
        let lower = req.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer secret-key"));
        assert!(lower.contains("x-dimmscope-organization: org-7"));
        assert!(req.contains(&format!(
            "\"schema_version\":{}",
            dimmscope_report::REPORT_SCHEMA_VERSION
        )));
    }

    #[test]
    fn auth_and_http_errors_are_mapped() {
        let (url, _rx) = one_shot_server("401 Unauthorized", "{}".into());
        let client = CloudClient::new(CloudClientConfig::new(url)).unwrap();
        assert_eq!(
            client.upload_report(&report()),
            Err(CloudError::Authentication(401))
        );
        let (url, _rx) = one_shot_server("500 Internal Server Error", "boom".into());
        let client = CloudClient::new(CloudClientConfig::new(url)).unwrap();
        assert!(matches!(
            client.upload_report(&report()),
            Err(CloudError::Http { status: 500, .. })
        ));
    }

    #[test]
    fn history_is_parsed() {
        let body = serde_json::to_string(&vec![report(), report()]).unwrap();
        let (url, rx) = one_shot_server("200 OK", body);
        let client = CloudClient::new(CloudClientConfig::new(url)).unwrap();
        assert_eq!(client.get_history(2).unwrap().len(), 2);
        assert!(rx.recv().unwrap().starts_with("GET /api/reports?limit=2 "));
    }

    #[test]
    fn config_validation() {
        assert!(CloudClient::new(CloudClientConfig::new("")).is_err());
        assert!(CloudClient::new(CloudClientConfig::new("ftp://x")).is_err());
        assert!(CloudClient::new(CloudClientConfig::new("https://example.com")).is_ok());
        let insecure = CloudClientConfig {
            api_key: Some("k".into()),
            ..CloudClientConfig::new("http://example.com")
        };
        assert!(matches!(
            CloudClient::new(insecure),
            Err(CloudError::Config(_))
        ));
        let local = CloudClientConfig {
            api_key: Some("k".into()),
            ..CloudClientConfig::new("http://localhost:8080")
        };
        assert!(CloudClient::new(local).is_ok());
    }

    #[test]
    fn rejects_non_report_json() {
        let client = CloudClient::new(CloudClientConfig::new("https://example.com")).unwrap();
        assert!(matches!(
            client.upload_report_json("{\"hello\":1}"),
            Err(CloudError::Serialization(_))
        ));
    }

    #[test]
    fn unreachable_server_is_a_network_error() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let client = CloudClient::new(CloudClientConfig {
            timeout: Duration::from_secs(2),
            ..CloudClientConfig::new(format!("http://127.0.0.1:{port}"))
        })
        .unwrap();
        assert!(matches!(
            client.upload_report(&report()),
            Err(CloudError::Network(_))
        ));
    }
}
