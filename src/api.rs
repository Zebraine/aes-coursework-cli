use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method, Response, Url, redirect::Policy};
use serde_json::Value;

#[derive(Clone)]
pub struct Api {
    client: Client,
    base: Url,
    token: String,
}

pub fn normalize_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw.trim()).context("invalid Courseworks base URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP(S) base URL without credentials, query or fragment"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

// IDs occupy one path segment. AES shell IDs also contain colons.
pub fn check_id(id: &str) -> Result<&str> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b)),
        "invalid server ID"
    );
    Ok(id)
}

impl Api {
    pub fn new(base_url: &str, token: String) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let client = Client::builder()
            .redirect(Policy::none())
            .user_agent(concat!("cw/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(900))
            .build()?;
        Ok(Self {
            client,
            base: Url::parse(&format!("{base_url}/api/"))?,
            token,
        })
    }

    pub fn websocket(&self, channel: &str, session: Option<&str>) -> Result<Url> {
        let mut url = self.base.join(&format!("workspace/lab/{channel}"))?;
        url.set_scheme(if self.base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        })
        .map_err(|_| anyhow::anyhow!("invalid WebSocket scheme"))?;
        url.query_pairs_mut().append_pair("token", &self.token);
        if let Some(id) = session {
            url.query_pairs_mut().append_pair("sessionId", id);
        }
        Ok(url)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        query: &[(&str, &str)],
    ) -> Result<Response> {
        let url = self.base.join(path)?;
        let mut request = self.client.request(method.clone(), url).query(query);
        if !matches!(path, "auth/login" | "health") && self.has_token() {
            request = request.bearer_auth(&self.token);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("{method} {path}"))?;
        let status = response.status();
        if !status.is_success() {
            let error = response.json::<Value>().await.unwrap_or_default();
            let detail = error["message"]
                .as_str()
                .unwrap_or("unexpected HTTP response");
            bail!("{method} {path} returned {status}: {detail}");
        }
        Ok(response)
    }

    pub async fn download(&self) -> Result<Response> {
        self.request(Method::GET, "workspace/export.zip", None, &[])
            .await
    }

    pub fn has_token(&self) -> bool {
        !self.token.is_empty()
    }

    pub async fn health(&self) -> Result<Value> {
        self.get("health").await
    }

    pub async fn put(&self, path: &str, body: Value) -> Result<Value> {
        self.request(Method::PUT, path, Some(&body), &[])
            .await?
            .json()
            .await
            .with_context(|| format!("invalid JSON from {path}"))
    }

    pub async fn post_no_content(&self, path: &str) -> Result<()> {
        self.request(Method::POST, path, None, &[]).await?;
        Ok(())
    }

    pub async fn get(&self, path: &str) -> Result<Value> {
        self.query(path, &[]).await
    }

    pub async fn query(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        self.request(Method::GET, path, None, params)
            .await?
            .json()
            .await
            .with_context(|| format!("invalid JSON from {path}"))
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.request(Method::POST, path, Some(&body), &[])
            .await?
            .json()
            .await
            .with_context(|| format!("invalid JSON from {path}"))
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        self.request(Method::DELETE, path, None, &[]).await?;
        Ok(())
    }
}

pub fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("missing or invalid {key} in server response"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_urls_encode_credentials_and_preserve_prefix() {
        let api = Api::new("https://courseworks.example.edu/prefix", "+x&y=".into()).unwrap();
        let url = api.websocket("terminal", Some("ws:shell:a")).unwrap();
        assert_eq!(url.scheme(), "wss");
        assert_eq!(url.path(), "/prefix/api/workspace/lab/terminal");
        assert_eq!(
            url.query(),
            Some("token=%2Bx%26y%3D&sessionId=ws%3Ashell%3Aa")
        );
        assert!(check_id("../new").is_err());
        assert!(normalize_url("file:///etc").is_err());
    }
}
