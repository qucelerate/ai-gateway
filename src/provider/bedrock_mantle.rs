//! Bedrock's OpenAI-compatible endpoint, Mantle (#618): the
//! `bedrock-mantle` family. Requests are OpenAI chat completions and
//! embeddings, sent to `https://bedrock-mantle.{region}.api.aws/v1` and
//! signed with SigV4 for service `bedrock-mantle` by the same AWS identity
//! a `bedrock` connection uses (the gateway's own, or a tenant's role it
//! assumes). Some models Bedrock serves only here, and the AWS Price List
//! prices them only here (`{model}-mantle-standard`).

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::header;
use url::Url;

use crate::{
    aws_credentials::AwsCredentialSource,
    config::{BedrockConfig, OpenAiCompatibleConfig},
    domain::inference::{ProviderError, ProviderErrorCategory},
};

use super::openai_compatible::{OpenAiCompatibleAdapter, RequestSigner};

/// The SigV4 service name Mantle signs for.
pub(crate) const AWS_SERVICE: &str = "bedrock-mantle";

/// Mantle's base URL in `region`.
pub(crate) fn base_url(region: &str) -> String {
    format!("https://bedrock-mantle.{region}.api.aws/v1")
}

/// The adapter for a `bedrock-mantle` connection configured as `config`:
/// its region and AWS identity, at `BEDROCK_MANTLE_BASE_URL` or the
/// region's own endpoint.
pub(crate) fn adapter(config: &BedrockConfig) -> Result<OpenAiCompatibleAdapter, ProviderError> {
    let adapter = OpenAiCompatibleAdapter::new(&OpenAiCompatibleConfig {
        base_url: config
            .mantle_base_url
            .clone()
            .unwrap_or_else(|| base_url(&config.region)),
        api_key: None,
        extra_headers: Vec::new(),
        request_stream_usage: true,
        request_timeout: config.request_timeout,
        connect_timeout: config.connect_timeout,
        max_response_bytes: config.max_response_bytes,
        pinned_client: None,
    })?;
    // Mantle ends a stream after its usage chunk, with no `[DONE]`.
    Ok(adapter
        .ending_without_done()
        .with_signer(Arc::new(SigV4Signer {
            credentials: config.credentials.clone(),
            region: config.region.clone(),
            timeout: config.request_timeout,
        })))
}

/// Signs each request for Mantle with the connection's AWS credentials.
#[derive(Debug)]
struct SigV4Signer {
    credentials: AwsCredentialSource,
    region: String,
    timeout: Duration,
}

#[async_trait]
impl RequestSigner for SigV4Signer {
    async fn sign(
        &self,
        method: &str,
        url: &Url,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<Vec<(header::HeaderName, header::HeaderValue)>, ProviderError> {
        // Failing to get credentials means nothing was sent; a refused role
        // assumption is an authentication failure, as for `bedrock`.
        let credentials = self
            .credentials
            .get_within(self.timeout)
            .await
            .map_err(super::credentials_error)?;
        let headers: Vec<(&str, &str)> = content_type
            .map(|value| vec![("content-type", value)])
            .unwrap_or_default();
        crate::aws::sign(
            &credentials,
            &self.region,
            AWS_SERVICE,
            &crate::aws::SignedRequest {
                method,
                url,
                headers: &headers,
                body,
            },
            &crate::aws::amz_date_now(),
        )
        .map_err(|_| ProviderError::new(ProviderErrorCategory::Internal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> BedrockConfig {
        BedrockConfig {
            base_url: "https://bedrock-runtime.us-east-2.amazonaws.com".into(),
            control_base_url: "https://bedrock.us-east-2.amazonaws.com".into(),
            region: "us-east-2".into(),
            credentials: AwsCredentialSource::fixed(crate::aws::AwsCredentials {
                access_key_id: "AKIDEXAMPLE".into(),
                secret_access_key: zeroize::Zeroizing::new("test-secret".into()),
                session_token: None,
            }),
            sts_endpoint: None,
            s3_base_url: None,
            polly_base_url: None,
            mantle_base_url: None,
            transcribe_base_url: None,
            request_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(1),
            max_response_bytes: 1024 * 1024,
        }
    }

    #[test]
    fn the_regions_endpoint_unless_configured() {
        assert_eq!(
            base_url("us-east-2"),
            "https://bedrock-mantle.us-east-2.api.aws/v1"
        );
        assert!(adapter(&config()).is_ok());
        let in_region = config().in_region("eu-west-1");
        assert_eq!(in_region.mantle_base_url, None);
    }

    #[tokio::test]
    async fn requests_are_signed_for_bedrock_mantle_in_the_connections_region() {
        let signer = SigV4Signer {
            credentials: config().credentials,
            region: "us-east-2".into(),
            timeout: Duration::from_secs(5),
        };
        let url =
            Url::parse("https://bedrock-mantle.us-east-2.api.aws/v1/chat/completions").unwrap();
        let headers = signer
            .sign("POST", &url, Some("application/json"), b"{}")
            .await
            .unwrap();
        let authorization = headers
            .iter()
            .find(|(name, _)| *name == header::AUTHORIZATION)
            .map(|(_, value)| value.to_str().unwrap().to_owned())
            .expect("authorization");
        assert!(
            authorization.contains("/us-east-2/bedrock-mantle/aws4_request"),
            "{authorization}"
        );
        assert!(authorization.contains("content-type"), "{authorization}");
        // A bodiless GET signs no content type it does not send.
        let headers = signer.sign("GET", &url, None, b"").await.unwrap();
        let authorization = headers
            .iter()
            .find(|(name, _)| *name == header::AUTHORIZATION)
            .map(|(_, value)| value.to_str().unwrap().to_owned())
            .unwrap();
        assert!(!authorization.contains("content-type"), "{authorization}");
    }
}
