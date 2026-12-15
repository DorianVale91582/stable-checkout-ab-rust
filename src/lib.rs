use std::env;
use std::fmt;
use std::fs;
use std::process::Command;
use std::thread;
use std::time::Duration;

pub const INFRAI_BASE_URL: &str = "https://api.infrai.cc";
const EXPERIMENT_KEY: &str = "checkout-flow";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    MissingApiKey,
    Transport(String),
    InvalidEnvelope(String),
    Rejected { code: String, message: String, status: u16 },
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingApiKey => write!(f, "INFRAI_API_KEY is not set"),
            Self::Transport(message) => write!(f, "transport error: {message}"),
            Self::InvalidEnvelope(message) => write!(f, "invalid envelope: {message}"),
            Self::Rejected { code, message, status } => {
                write!(f, "Infrai rejected request ({status}, {code}): {message}")
            }
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    BadRequest(String),
    UpstreamRejected { code: String, status: u16 },
    Dependency(String),
}

impl ServiceError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::UpstreamRejected { status, .. } if (400..500).contains(status) => *status,
            Self::UpstreamRejected { .. } | Self::Dependency(_) => 502,
        }
    }
}

impl From<ClientError> for ServiceError {
    fn from(value: ClientError) -> Self {
        match value {
            ClientError::Rejected { code, status, .. } => Self::UpstreamRejected { code, status },
            other => Self::Dependency(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutVariant { Control, Streamlined }

impl CheckoutVariant {
    pub fn as_str(&self) -> &'static str {
        match self { Self::Control => "control", Self::Streamlined => "streamlined" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderUpdate {
    pub order_id: String,
    pub checkout: &'static str,
    pub fulfillment: &'static str,
    pub receipt: &'static str,
    pub customer_update: &'static str,
    pub variant: CheckoutVariant,
}

#[derive(Clone)]
pub struct InfraiClient {
    base_url: String,
    api_key: String,
}

impl InfraiClient {
    pub fn from_env() -> Result<Self, ClientError> {
        let api_key = env::var("INFRAI_API_KEY").map_err(|_| ClientError::MissingApiKey)?;
        Ok(Self { base_url: INFRAI_BASE_URL.to_string(), api_key })
    }

    async fn get(&self, path: &str) -> Result<serde_json::Value, ClientError> {
        let url = format!("{}{path}", self.base_url);
        for attempt in 0..4 {
            let header_path = env::temp_dir().join(format!(
                "stable-checkout-headers-{}-{attempt}",
                std::process::id()
            ));
            let output = Command::new("curl")
                .args(["--silent", "--show-error", "--request", "GET", "--header"])
                .arg(format!("Authorization: Bearer {}", self.api_key))
                .arg("--dump-header")
                .arg(&header_path)
                .args(["--write-out", "\n%{http_code}", &url])
                .output()
                .map_err(|error| ClientError::Transport(error.to_string()))?;
            let headers = fs::read_to_string(&header_path).unwrap_or_default();
            let _ = fs::remove_file(&header_path);
            if !output.status.success() {
                return Err(ClientError::Transport(String::from_utf8_lossy(&output.stderr).into()));
            }
            let raw = String::from_utf8(output.stdout)
                .map_err(|error| ClientError::InvalidEnvelope(error.to_string()))?;
            let (body, status_text) = raw.rsplit_once('\n')
                .ok_or_else(|| ClientError::InvalidEnvelope("missing HTTP status".into()))?;
            let status = status_text.parse::<u16>()
                .map_err(|_| ClientError::InvalidEnvelope("non-numeric HTTP status".into()))?;

            // Decode the envelope before classifying the HTTP response.
            let envelope: serde_json::Value = serde_json::from_str(body)
                .map_err(|error| ClientError::InvalidEnvelope(error.to_string()))?;
            let ok = envelope.get("ok").and_then(serde_json::Value::as_bool).ok_or_else(|| {
                ClientError::InvalidEnvelope("missing boolean ok field".into())
            })?;
            if !ok {
                let code = json_string(&envelope["error"], "code").unwrap_or_else(|| "REQUEST_REJECTED".into());
                let message = json_string(&envelope["error"], "message").unwrap_or_else(|| "request rejected".into());
                if status == 429 && attempt < 3 {
                    let retry_after = retry_after_seconds(&headers)
                        .map(Duration::from_secs)
                        .unwrap_or_else(|| Duration::from_millis(250 * (1_u64 << attempt)));
                    thread::sleep(retry_after);
                    continue;
                }
                return Err(ClientError::Rejected { code, message, status });
            }
            if status >= 500 {
                return Err(ClientError::Transport(format!("HTTP status {status}")));
            }
            return Ok(envelope);
        }
        Err(ClientError::Transport("retry budget exhausted".into()))
    }

    pub async fn experiment_seed(&self) -> Result<String, ClientError> {
        let envelope = self.get(&format!("/v1/flags/get_value/{EXPERIMENT_KEY}")).await?;
        json_scalar(&envelope["data"], "value")
            .ok_or_else(|| ClientError::InvalidEnvelope("data.value is missing".into()))
    }

    pub async fn resolve_user(&self, user_id: &str) -> Result<String, ClientError> {
        let envelope = self.get(&format!("/v1/auth/user/get/{user_id}")).await?;
        json_string(&envelope["data"], "id").or_else(|| json_string(&envelope["data"], "user_id"))
            .ok_or_else(|| ClientError::InvalidEnvelope("resolved user id is missing".into()))
    }
}

pub fn stable_variant(user_id: &str, experiment_seed: &str) -> CheckoutVariant {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in experiment_seed.bytes().chain([b':']).chain(user_id.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    if hash % 2 == 0 { CheckoutVariant::Control } else { CheckoutVariant::Streamlined }
}

pub async fn process_order(
    client: &InfraiClient,
    user_id: &str,
    order_id: &str,
) -> Result<OrderUpdate, ServiceError> {
    if user_id.is_empty() || order_id.is_empty() {
        return Err(ServiceError::BadRequest("user_id and order_id are required".into()));
    }
    let resolved_user = client.resolve_user(user_id).await?;
    let seed = client.experiment_seed().await?;
    Ok(OrderUpdate {
        order_id: order_id.to_string(),
        checkout: "accepted",
        fulfillment: "queued",
        receipt: "scheduled",
        customer_update: "order_confirmed",
        variant: stable_variant(&resolved_user, &seed),
    })
}

fn json_string(source: &serde_json::Value, key: &str) -> Option<String> {
    source.get(key)?.as_str().map(str::to_owned)
}

fn json_scalar(source: &serde_json::Value, key: &str) -> Option<String> {
    match source.get(key)? {
        serde_json::Value::String(value) => Some(value.clone()),
        value @ (serde_json::Value::Bool(_) | serde_json::Value::Number(_)) => Some(value.to_string()),
        _ => None,
    }
}

fn retry_after_seconds(headers: &str) -> Option<u64> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("retry-after")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_response_uses_value() {
        let envelope: serde_json::Value = serde_json::from_str(
            r#"{"ok":true,"data":{"value":"checkout-flow-v3"}}"#,
        ).unwrap();
        assert_eq!(json_scalar(&envelope["data"], "value").as_deref(), Some("checkout-flow-v3"));
    }

    #[test]
    fn escaped_flag_values_are_decoded_before_hashing() {
        let envelope: serde_json::Value = serde_json::from_str(
            r#"{"ok":true,"value":"decoy","data":{"value":"checkout\"flow\\v3\n\u4e2d\ud83d\ude80"}}"#,
        ).unwrap();
        let seed = json_scalar(&envelope["data"], "value").unwrap();
        assert_eq!(seed, "checkout\"flow\\v3\n中🚀");
        assert_eq!(stable_variant("user_42", &seed), stable_variant("user_42", "checkout\"flow\\v3\n中🚀"));
    }

    #[test]
    fn same_resolved_user_keeps_checkout_variant() {
        let first = stable_variant("user_42", "checkout-flow-v3");
        let repeat = stable_variant("user_42", "checkout-flow-v3");
        assert_eq!(first, repeat);
        assert_eq!(first, CheckoutVariant::Control);
    }

    #[test]
    fn business_rejection_keeps_client_status() {
        let error = ServiceError::from(ClientError::Rejected {
            code: "INVALID_ARGUMENT".into(), message: "invalid input".into(), status: 400,
        });
        assert_eq!(error.http_status(), 400);
    }
}
