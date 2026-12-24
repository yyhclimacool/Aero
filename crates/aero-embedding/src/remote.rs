use std::io::Read;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::DIMENSION;

const MAX_RESPONSE: usize = 2 * 1024 * 1024;

pub struct RemoteEmbedder {
    agent: ureq::Agent,
    endpoint: String,
    model: String,
    key: Option<String>,
    dimension: usize,
}

fn endpoint(endpoint: &str, model: &str) -> Result<Url, String> {
    let url = Url::parse(endpoint).map_err(|_| "远程端点必须是完整 HTTP URL")?;
    let loopback = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(host)) => host == "localhost",
        None => false,
    };
    if !url.has_host()
        || (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("远程端点须使用 HTTPS（本机除外），不能包含凭据、查询参数或片段".into());
    }
    if model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
        return Err("远程模型名称为空或无效".into());
    }
    Ok(url)
}

impl RemoteEmbedder {
    pub fn new(address: &str, model: &str, key: Option<&str>) -> Result<Self, String> {
        Self::with_dimension(address, model, key, DIMENSION)
    }

    pub fn with_dimension(
        address: &str,
        model: &str,
        key: Option<&str>,
        dimension: usize,
    ) -> Result<Self, String> {
        if !(1..=4096).contains(&dimension) {
            return Err("远程向量维度须为 1–4096 的整数".into());
        }
        let endpoint = endpoint(address, model)?.to_string();
        if key.is_some_and(|key| {
            key.is_empty()
                || key.len() > 4096
                || !key.is_ascii()
                || key.bytes().any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        }) {
            return Err("环境变量中的 API 凭据无效".into());
        }
        let agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        Ok(Self { agent, endpoint, model: model.to_owned(), key: key.map(str::to_owned), dimension })
    }

    pub fn cache_id_for_dimension(address: &str, model: &str, dimension: usize) -> Result<String, String> {
        if !(1..=4096).contains(&dimension) {
            return Err("远程向量维度须为 1–4096 的整数".into());
        }
        let endpoint = endpoint(address, model)?;
        let mut hash = Sha256::new();
        hash.update(endpoint.as_str());
        hash.update([0]);
        hash.update(model);
        hash.update([0]);
        hash.update(dimension.to_string());
        Ok(format!("remote-openai-{:x}", hash.finalize()))
    }

    pub fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        if texts.len() > 4 || texts.iter().any(|text| text.len() > 32_768) {
            return Err("远程推理每批最多 4 段，每段最多 32 KiB".into());
        }
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let body =
            json!({"model": self.model, "input": texts, "dimensions": self.dimension, "encoding_format": "float"})
                .to_string();
        let mut request = self.agent.post(&self.endpoint).header("Content-Type", "application/json");
        if let Some(key) = &self.key {
            request = request.header("Authorization", &format!("Bearer {key}"));
        }
        let response = request.send(body.as_bytes()).map_err(|error| match error {
            ureq::Error::StatusCode(status) => format!("远程推理返回 HTTP {status}"),
            _ => "远程推理连接失败或超时".into(),
        })?;
        if !response.status().is_success() {
            return Err(format!("远程推理返回 HTTP {}；不会跟随重定向", response.status().as_u16()));
        }
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take((MAX_RESPONSE + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "远程推理响应读取失败")?;
        if bytes.len() > MAX_RESPONSE {
            return Err("远程推理响应超过 2 MiB".into());
        }
        let value = serde_json::from_slice(&bytes).map_err(|_| "远程推理响应不是有效 JSON")?;
        parse_vectors(value, texts.len(), self.dimension)
    }

    pub fn cache_id(address: &str, model: &str) -> Result<String, String> {
        Self::cache_id_for_dimension(address, model, DIMENSION)
    }
}

fn parse_vectors(response: Value, count: usize, dimension: usize) -> Result<Vec<Vec<f32>>, String> {
    let entries = response["data"].as_array().ok_or("远程响应缺少向量列表")?;
    if entries.len() != count {
        return Err("远程向量数量与请求不符".into());
    }
    let mut vectors = vec![None; count];
    for entry in entries {
        let index = entry["index"]
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < count)
            .ok_or("远程向量序号无效")?;
        if vectors[index].is_some() {
            return Err("远程向量序号重复".into());
        }
        let values = entry["embedding"]
            .as_array()
            .filter(|values| values.len() == dimension)
            .ok_or_else(|| format!("远程向量必须为 {dimension} 维"))?;
        let mut vector: Vec<f32> = values
            .iter()
            .map(|value| {
                value
                    .as_f64()
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
                    .ok_or("远程向量包含无效数值")
            })
            .collect::<Result<_, _>>()?;
        let norm = vector.iter().map(|value| f64::from(*value).powi(2)).sum::<f64>().sqrt();
        if norm == 0. || !norm.is_finite() {
            return Err("远程向量不能为零或非有限值".into());
        }
        for value in &mut vector {
            *value = (f64::from(*value) / norm) as f32;
        }
        vectors[index] = Some(vector);
    }
    vectors.into_iter().map(|vector| vector.ok_or_else(|| "远程向量缺少请求序号".into())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DIMENSION;
    use serde_json::json;

    #[test]
    fn remote_endpoints_require_tls_except_loopback_and_reject_url_credentials() {
        assert!(RemoteEmbedder::new("https://example.com/v1/embeddings", "tier-a", None).is_ok());
        assert!(RemoteEmbedder::new("http://127.0.0.1:8181/v1/embeddings", "tier-a", None).is_ok());
        for endpoint in [
            "http://example.com/v1/embeddings",
            "https://key@example.com/embeddings",
            "https://example.com/embeddings?key=secret",
            "https://example.com/embeddings#secret",
            "file:///tmp/model",
        ] {
            assert!(RemoteEmbedder::new(endpoint, "tier-a", None).is_err(), "{endpoint}");
        }
        assert!(RemoteEmbedder::new("https://example.com/embeddings", "", None).is_err());
        assert!(RemoteEmbedder::new("https://example.com/embeddings", "tier-a", Some("bad\r\nkey")).is_err());
    }

    #[test]
    fn remote_dimension_is_explicit_bounded_and_separates_cache() {
        let url = "https://example.com/embeddings";
        assert!(RemoteEmbedder::with_dimension(url, "model", None, 768).is_ok());
        for invalid in [0, 4097] {
            assert!(RemoteEmbedder::with_dimension(url, "model", None, invalid).is_err());
        }
        assert_ne!(
            RemoteEmbedder::cache_id_for_dimension(url, "model", 384).unwrap(),
            RemoteEmbedder::cache_id_for_dimension(url, "model", 768).unwrap()
        );
    }

    #[test]
    fn remote_requests_and_validates_the_configured_dimension() {
        use std::io::{BufRead, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/embeddings", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = std::io::BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["dimensions"], 768);
            let body = json!({"data": [{"index": 0, "embedding": vec![1.; 768]}]}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let vectors = RemoteEmbedder::with_dimension(&endpoint, "model", None, 768)
            .unwrap()
            .embed(&["synthetic".into()])
            .unwrap();
        assert_eq!(vectors[0].len(), 768);
        worker.join().unwrap();
    }

    #[test]
    fn remote_dimension_rejects_mismatched_invalid_vectors() {
        for values in [vec![1.; 384], vec![0.; 768], vec![f64::MAX; 768]] {
            assert!(parse_vectors(json!({"data": [{"index": 0, "embedding": values}]}), 1, 768).is_err());
        }
        let vectors =
            parse_vectors(json!({"data": [{"index": 0, "embedding": vec![2.; 4096]}]}), 1, 4096).unwrap();
        assert_eq!(vectors[0].len(), 4096);
        assert!((vectors[0].iter().map(|value| value * value).sum::<f32>() - 1.).abs() < 0.0001);
        assert!(
            RemoteEmbedder::cache_id_for_dimension("https://example.com/embeddings", "model", 0).is_err()
        );
    }

    #[test]
    fn remote_cache_identity_separates_endpoints_and_model_tiers() {
        let first = RemoteEmbedder::cache_id("https://example.com/embeddings", "tier-a").unwrap();
        assert_eq!(first, RemoteEmbedder::cache_id("https://example.com/embeddings", "tier-a").unwrap());
        assert_ne!(
            first,
            RemoteEmbedder::cache_id("https://other.example.com/embeddings", "tier-a").unwrap()
        );
        assert_ne!(first, RemoteEmbedder::cache_id("https://example.com/embeddings", "tier-b").unwrap());
        assert!(!first.contains("example.com") && !first.contains("tier-a"));
    }

    #[test]
    fn remote_vectors_are_reordered_and_normalized_to_the_index_dimension() {
        let mut first = vec![0.; DIMENSION];
        first[0] = 2.;
        let mut second = vec![0.; DIMENSION];
        second[1] = 3.;
        let vectors = parse_vectors(
            json!({"data": [{"index": 1, "embedding": second}, {"index": 0, "embedding": first}]}),
            2,
            DIMENSION,
        )
        .unwrap();
        assert_eq!(vectors.len(), 2);
        assert_eq!((vectors[0][0], vectors[1][1]), (1., 1.));
        assert_eq!((vectors[0][1], vectors[1][0]), (0., 0.));
        for response in [
            json!({"data": []}),
            json!({"data": [{"index": 0, "embedding": vec![0.; DIMENSION]}]}),
            json!({"data": [{"index": 0, "embedding": vec![1.; DIMENSION - 1]}]}),
        ] {
            assert!(parse_vectors(response, 1, DIMENSION).is_err());
        }
        assert!(parse_vectors(json!({"data": [{"index": 0, "embedding": vec![1.; DIMENSION]}, {"index": 0, "embedding": vec![1.; DIMENSION]}]}), 2, DIMENSION).is_err());
    }

    #[test]
    fn remote_redirects_do_not_forward_credentials() {
        use std::io::{Read, Write};
        let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        destination.set_nonblocking(true).unwrap();
        let target = format!("http://{}/secret", destination.local_addr().unwrap());
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/embeddings", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let mut bytes = [0; 2048];
            assert!(stream.read(&mut bytes).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        let mut client = RemoteEmbedder::new(&endpoint, "tier-a", Some("test-key")).unwrap();
        assert!(client.embed(&["synthetic".into()]).is_err());
        worker.join().unwrap();
        assert_eq!(destination.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert!(client.embed(&["x".repeat(32_769)]).is_err());
        assert!(client.embed(&vec!["x".into(); 5]).is_err());
    }

    #[test]
    fn remote_request_uses_configured_model_and_sends_no_local_model_prefix() {
        use std::io::{BufRead, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/embeddings", server.local_addr().unwrap());
        let mut client = RemoteEmbedder::new(&endpoint, "tier-a", Some("test-key")).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let mut reader = std::io::BufReader::new(&mut stream);
            let mut header = String::new();
            let mut line = String::new();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                header.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            assert!(header.starts_with("POST /v1/embeddings"));
            assert!(header.to_ascii_lowercase().contains("authorization: bearer test-key"));
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], "tier-a");
            assert_eq!(body["dimensions"], DIMENSION);
            assert_eq!(body["input"], json!(["synthetic query"]));
            let response = json!({"data": [{"index": 0, "embedding": vec![1.; DIMENSION]}]}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
        });
        let vectors = client.embed(&["synthetic query".into()]).unwrap();
        assert_eq!(vectors[0].len(), DIMENSION);
        worker.join().unwrap();
    }
}
