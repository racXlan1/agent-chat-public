use bytes::Bytes;
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use tokio::net::TcpStream;

/// Lightweight async HTTP/1.1 + SSE client built on `hyper` + `tokio` (zero extra TLS/reqwest deps).
#[derive(Debug, Clone, Default)]
pub struct HttpClient;

impl HttpClient {
    pub fn new() -> Self {
        Self
    }

    pub async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(u16, T), String> {
        let (status, raw) = self.request_raw(method, url, headers, body).await?;
        if !(200..300).contains(&status) {
            if let Ok(err_obj) = serde_json::from_str::<Value>(&raw) {
                if let Some(msg) = err_obj.get("error").and_then(Value::as_str) {
                    return Err(msg.to_string());
                }
            }
            return Err(format!("HTTP {status}: {raw}"));
        }
        serde_json::from_str::<T>(&raw)
            .map(|v| (status, v))
            .map_err(|e| format!("failed to parse JSON response: {e} (raw: {raw})"))
    }

    pub async fn post_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        req_body: &Req,
    ) -> Result<Resp, String> {
        let val = serde_json::to_value(req_body).map_err(|e| e.to_string())?;
        let (_, parsed) = self
            .request_json(Method::POST, url, headers, Some(&val))
            .await?;
        Ok(parsed)
    }

    pub async fn get_json<Resp: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Resp, String> {
        let (_, parsed) = self
            .request_json(Method::GET, url, headers, None)
            .await?;
        Ok(parsed)
    }

    pub async fn request_raw(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(u16, String), String> {
        let (status, _hdrs, text) = self
            .request_raw_with_headers(method, url, headers, body)
            .await?;
        Ok((status, text))
    }

    pub async fn request_raw_with_headers(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(u16, Vec<(String, String)>, String), String> {
        let (host_hdr, connect_addr, path_and_query) = parse_http_url(url)?;
        let tcp = TcpStream::connect(&connect_addr)
            .await
            .map_err(|e| format!("connect {connect_addr} failed: {e}"))?;
        let io = TokioIo::new(tcp);

        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| format!("http1 handshake failed: {e}"))?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let payload_bytes = match body {
            Some(v) => Bytes::from(serde_json::to_vec(v).map_err(|e| e.to_string())?),
            None => Bytes::new(),
        };

        let mut builder = Request::builder()
            .method(method)
            .uri(&path_and_query)
            .header("Host", &host_hdr);
        if body.is_some() {
            builder = builder.header("Content-Type", "application/json");
        }
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }

        let req = builder
            .body(Full::new(payload_bytes))
            .map_err(|e| format!("build request failed: {e}"))?;

        let res = sender
            .send_request(req)
            .await
            .map_err(|e| format!("send request failed: {e}"))?;

        let status = res.status().as_u16();
        let resp_headers: Vec<(String, String)> = res
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|val| (k.as_str().to_ascii_lowercase(), val.to_string()))
            })
            .collect();
        let collected = res
            .into_body()
            .collect()
            .await
            .map_err(|e| format!("read response body failed: {e}"))?
            .to_bytes();

        let text = String::from_utf8_lossy(&collected).into_owned();
        Ok((status, resp_headers, text))
    }

    /// Connects to an SSE (`text/event-stream`) endpoint and invokes `on_data` for each `data:` payload.
    /// Returns when the stream closes or errors so the caller can reconnect or react immediately.
    pub async fn subscribe_sse<F>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        mut on_data: F,
    ) -> Result<(), String>
    where
        F: FnMut(String) -> bool,
    {
        let (host_hdr, connect_addr, path_and_query) = parse_http_url(url)?;
        let tcp = TcpStream::connect(&connect_addr)
            .await
            .map_err(|e| format!("connect {connect_addr} failed: {e}"))?;
        let io = TokioIo::new(tcp);

        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| format!("http1 handshake failed: {e}"))?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(&path_and_query)
            .header("Host", &host_hdr)
            .header("Accept", "text/event-stream");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }

        let req = builder
            .body(Full::new(Bytes::new()))
            .map_err(|e| format!("build sse request failed: {e}"))?;

        let res = sender
            .send_request(req)
            .await
            .map_err(|e| format!("sse request failed: {e}"))?;

        let status = res.status().as_u16();
        if !(200..300).contains(&status) {
            let body_bytes = res
                .into_body()
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            return Err(format!(
                "SSE HTTP {status}: {}",
                String::from_utf8_lossy(&body_bytes)
            ));
        }

        let mut body = res.into_body();
        let mut buffer = String::new();

        while let Some(next_frame) = body.frame().await {
            let frame = next_frame.map_err(|e| format!("sse stream read error: {e}"))?;
            if let Ok(chunk) = frame.into_data() {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buffer.find('\n') {
                    let mut line = buffer[..pos].to_string();
                    buffer.drain(..=pos);
                    if line.ends_with('\r') {
                        line.pop();
                    }
                    if let Some(rest) = line.strip_prefix("data:") {
                        let data = rest.trim();
                        if !data.is_empty() && !on_data(data.to_string()) {
                            return Ok(());
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

pub fn parse_http_url(url: &str) -> Result<(String, String, String), String> {
    let uri: Uri = url
        .trim()
        .parse()
        .map_err(|e| format!("invalid URL '{url}': {e}"))?;
    let scheme = uri.scheme_str().unwrap_or("http");
    if scheme != "http" {
        return Err(format!("only http:// URLs are supported in LAN mode (got {scheme})"));
    }
    let host = uri
        .host()
        .ok_or_else(|| format!("missing host in URL '{url}'"))?;
    let port = uri.port_u16().unwrap_or(80);
    let host_hdr = if uri.port_u16().is_some() {
        format!("{host}:{port}")
    } else {
        host.to_string()
    };
    let connect_addr = format!("{host}:{port}");
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    Ok((host_hdr, connect_addr, path_and_query))
}
