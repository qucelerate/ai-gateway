//! Sampling options on the wire (D-057). `top_p` and `stop` are sent to
//! every chat provider; `seed` where the provider has one; `top_k` where
//! the provider takes it, and a provider that does not refuses a request
//! with it before anything is reserved ([`refuse_top_k`]), as the route
//! does ([`crate::domain::catalog::top_k_refusal`]).

use serde::Serialize;

use crate::domain::inference::{ChatRequest, ProviderError, ProviderErrorCategory};

/// OpenAI's names, flattened into an OpenAI-shaped chat body.
#[derive(Debug, Default, Serialize)]
pub(crate) struct WireSampling {
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    /// Not OpenAI's: sent only to OpenAI-compatible servers, which take it
    /// (vLLM, SGLang, llama.cpp, Ollama).
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stop: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<i64>,
}

/// Which options an OpenAI-shaped provider takes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Dialect {
    /// OpenAI, Azure OpenAI and Azure AI Foundry: `seed`, no `top_k` (a
    /// request with one is refused before it reaches the wire).
    OpenAi,
    /// Self-hosted OpenAI-compatible servers: `seed` and `top_k`.
    Compatible,
}

pub(crate) fn wire_sampling(request: &ChatRequest, dialect: Dialect) -> WireSampling {
    let sampling = &request.sampling;
    WireSampling {
        top_p: sampling.top_p,
        top_k: sampling
            .top_k
            .filter(|_| matches!(dialect, Dialect::Compatible)),
        stop: sampling.stop.clone(),
        seed: sampling.seed,
    }
}

/// Refuses, before anything is reserved, a request with `top_k` to a
/// provider that has none (D-057), rather than dropping it.
pub(crate) fn refuse_top_k(request: &ChatRequest) -> Result<(), ProviderError> {
    match request.sampling.top_k {
        Some(_) => Err(ProviderError::not_sent(
            ProviderErrorCategory::UnsupportedFeature,
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::inference::Sampling;
    use serde_json::json;

    fn request() -> ChatRequest {
        ChatRequest {
            sampling: Sampling {
                top_p: Some(0.5),
                top_k: Some(40),
                stop: vec!["END".into()],
                seed: Some(7),
            },
            ..ChatRequest::default()
        }
    }

    #[test]
    fn openai_takes_all_but_top_k_and_compatible_servers_take_all() {
        assert_eq!(
            serde_json::to_value(wire_sampling(&request(), Dialect::OpenAi)).unwrap(),
            json!({"top_p": 0.5, "stop": ["END"], "seed": 7})
        );
        assert_eq!(
            serde_json::to_value(wire_sampling(&request(), Dialect::Compatible)).unwrap(),
            json!({"top_p": 0.5, "top_k": 40, "stop": ["END"], "seed": 7})
        );
        assert_eq!(
            serde_json::to_value(wire_sampling(&ChatRequest::default(), Dialect::Compatible))
                .unwrap(),
            json!({})
        );
    }

    #[test]
    fn top_k_is_refused_unsent_where_the_provider_has_none() {
        let error = refuse_top_k(&request()).unwrap_err();
        assert_eq!(error.category(), ProviderErrorCategory::UnsupportedFeature);
        assert!(error.was_not_sent());
        assert!(refuse_top_k(&ChatRequest::default()).is_ok());
    }
}
