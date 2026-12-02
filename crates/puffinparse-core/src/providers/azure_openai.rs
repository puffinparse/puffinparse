//! Azure OpenAI vision-LLM document parsing through the v1 Responses API
//! (`POST {endpoint}/openai/v1/responses`).
//!
//! The model part of `azure_openai/<deployment>` is the caller's **deployment name**, sent as the
//! body's `model` with its case kept (see [`crate::model::DEPLOYMENT_PROVIDERS`]). The key goes in
//! the `api-key` header. Everything else (the `input_file` / `input_image` document part, the
//! prompt, strict structured outputs, response parsing) is the [`super::openai`] call, shared
//! through [`openai::respond_at`].
//!
//! A deployment name does not say which model it runs, so pricing and the `temperature` /
//! `reasoning` choice come from the optional base model: `provider_options.base_model`, else the
//! deployment's entry in `AZURE_OPENAI_MODEL` (a single model or `deployment=model,...` pairs),
//! else the deployment name itself when it is an OpenAI model id (see [`resolve_base_model`]).
//! Known to the openai price table, it prices the call from its token usage; otherwise the cost is
//! unknown (`None`) and neither sampling field is sent.

use super::openai::{self, Auth, Target};
use super::vlm::{self, Answer, Completion};
use crate::error::{Error, Result};
use crate::provider::{self, Provider};
use crate::types::{DocumentRequest, ExtractRequest, ExtractResponse, Mode, ParseResponse};
use async_trait::async_trait;
use serde_json::Value;

pub const NAME: &str = "azure_openai";
const ENV_KEY: &str = "AZURE_OPENAI_API_KEY";
const ENV_ENDPOINT: &str = "AZURE_OPENAI_ENDPOINT";
/// The OpenAI model the deployments run, e.g. `gpt-5.6-luna`, or a per-deployment map
/// `Sol-Prod=gpt-6.1-sol,gpt-6-luna` (pricing and sampling only).
pub const ENV_MODEL: &str = "AZURE_OPENAI_MODEL";
/// `provider_options` key overriding [`ENV_MODEL`] per call; consumed, never forwarded.
const OPT_BASE_MODEL: &str = "base_model";
const KEY_HEADER: &str = "api-key";

/// Modes this provider serves; mirrors the registry entry in `model.rs`.
pub const MODES: &[Mode] = &[Mode::Parse, Mode::Ocr, Mode::Extract];

#[derive(Debug, Default, Clone, Copy)]
pub struct AzureOpenAi;

#[async_trait]
impl Provider for AzureOpenAi {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn parse(&self, request: &DocumentRequest, model: &str) -> Result<ParseResponse> {
        let prompt = vlm::parse_prompt(request, Answer::Json);
        let base = base_model(request, model)?;
        let call =
            respond(request, model, base.as_deref(), &prompt, openai::PARSE_SCHEMA_NAME, vlm::pages_schema()).await?;
        let cost = call_cost(base.as_deref(), &call);
        let mut resp = vlm::parse_response(NAME, &[], request, model, call);
        resp.usage.provider_cost_usd = cost;
        Ok(resp)
    }

    async fn extract(&self, request: &ExtractRequest, model: &str) -> Result<ExtractResponse> {
        let prompt = vlm::extract_prompt(request, Answer::Json);
        let base = base_model(&request.document, model)?;
        let call = respond(
            &request.document,
            model,
            base.as_deref(),
            &prompt,
            openai::EXTRACT_SCHEMA_NAME,
            request.schema.clone(),
        )
        .await?;
        let cost = call_cost(base.as_deref(), &call);
        let mut resp = vlm::extract_response(NAME, &[], request, model, call);
        resp.usage.provider_cost_usd = cost;
        Ok(resp)
    }
}

async fn respond(
    request: &DocumentRequest,
    deployment: &str,
    base: Option<&str>,
    prompt: &str,
    schema_name: &str,
    schema: Value,
) -> Result<Completion> {
    check_deployment(deployment)?;
    let api_key = provider::resolve_api_key(request, ENV_KEY, NAME)?;
    let target = target(request, &api_key, base)?;
    openai::respond_at(&target, request, deployment, prompt, schema_name, schema).await
}

/// The call's destination: `{endpoint}/openai/v1/responses` with the `api-key` header.
fn target<'a>(request: &DocumentRequest, api_key: &'a str, base: Option<&'a str>) -> Result<Target<'a>> {
    Ok(Target {
        name: NAME,
        url: format!("{}/openai/v1/responses", resolve_endpoint(request)?),
        auth: Auth::Header(KEY_HEADER, api_key),
        // Only a base model PuffinParse knows decides temperature vs reasoning; an unknown one (a
        // fine-tune, a typo) gets neither, like no base model at all.
        sampling_model: base.filter(|b| openai::per_page_estimate(b).is_some()),
        private_options: &[OPT_BASE_MODEL],
    })
}

/// The registry placeholder (`azure_openai/<deployment>`, what a bare `azure_openai` resolves to)
/// is not a deployment; ask for the real name instead of sending it.
fn check_deployment(deployment: &str) -> Result<()> {
    if crate::model::valid_deployment_name(deployment) {
        return Ok(());
    }
    Err(Error::input(format!(
        "azure_openai needs your deployment name as the model: azure_openai/<deployment-name> (got '{deployment}')"
    ))
    .with_provider(NAME))
}

/// Endpoint: request `base_url`, then `AZURE_OPENAI_ENDPOINT`. There is no default.
fn resolve_endpoint(request: &DocumentRequest) -> Result<String> {
    let endpoint = normalize_endpoint(&provider::resolve_base_url(request, ENV_ENDPOINT, ""));
    if endpoint.is_empty() {
        return Err(Error::authentication(format!(
            "no endpoint for azure_openai: set {ENV_ENDPOINT} (e.g. https://<resource>.openai.azure.com) or pass base_url"
        ))
        .with_provider(NAME));
    }
    Ok(endpoint)
}

/// `https://<resource>.openai.azure.com` (or `.cognitiveservices.azure.com`), tolerating a
/// trailing `/` and a trailing `/openai` or `/openai/v1` as copied from the portal.
fn normalize_endpoint(raw: &str) -> String {
    let mut e = raw.trim().trim_end_matches('/');
    for suffix in ["/openai/v1", "/openai"] {
        if let Some(stripped) = e.strip_suffix(suffix) {
            e = stripped.trim_end_matches('/');
            break;
        }
    }
    e.to_string()
}

/// The OpenAI model behind `deployment` for this request (see [`resolve_base_model`]).
fn base_model(request: &DocumentRequest, deployment: &str) -> Result<Option<String>> {
    let option = request.option(OPT_BASE_MODEL).and_then(Value::as_str);
    resolve_base_model(option, env_base_model().as_deref(), deployment)
}

fn env_base_model() -> Option<String> {
    std::env::var(ENV_MODEL).ok()
}

/// The OpenAI model a deployment runs, first match wins:
///
/// 1. `provider_options.base_model` (one call);
/// 2. the deployment's own entry in `AZURE_OPENAI_MODEL` (`Sol-Prod=gpt-6.1-sol,...`);
/// 3. the deployment name itself, lowercased, when it is a model in the openai price table (a
///    deployment literally named `gpt-6.1-sol`): what the deployment is called is more specific
///    than a default for all of them;
/// 4. the bare model in `AZURE_OPENAI_MODEL` (`gpt-6-luna`, or a bare entry of a map), for every
///    other deployment.
///
/// `None` when nothing applies. A malformed `AZURE_OPENAI_MODEL` is an `input` error, checked even
/// when the option is given so a broken setting is noticed on the first call.
fn resolve_base_model(option: Option<&str>, env: Option<&str>, deployment: &str) -> Result<Option<String>> {
    let env = env.map(parse_env_models).transpose()?.unwrap_or_default();
    Ok(option
        .and_then(clean_base_model)
        .or_else(|| env.by_deployment.get(deployment).cloned())
        .or_else(|| inferred_base_model(deployment))
        .or_else(|| env.default.clone()))
}

/// `AZURE_OPENAI_MODEL`, parsed: a default for every deployment and per-deployment entries.
#[derive(Debug, Default, PartialEq)]
struct EnvModels {
    default: Option<String>,
    /// Deployment name (case kept) to base model (cleaned).
    by_deployment: std::collections::BTreeMap<String, String>,
}

impl EnvModels {
    #[cfg(test)]
    fn for_deployment(&self, deployment: &str) -> Option<String> {
        self.by_deployment.get(deployment).or(self.default.as_ref()).cloned()
    }
}

/// Parse `AZURE_OPENAI_MODEL`: comma-separated entries, each `deployment=model` or a bare `model`
/// (the default; at most one). A single bare model, today's form, is the one-entry case. Empty
/// entries are skipped, so a blank value means unset.
fn parse_env_models(raw: &str) -> Result<EnvModels> {
    let bad = |entry: &str, why: &str| {
        Error::input(format!(
            "{ENV_MODEL}: {why} in '{entry}'; expected one OpenAI model (gpt-6-luna) or comma-separated \
             deployment=model entries with at most one bare default (Sol-Prod=gpt-6.1-sol,Luna-Eu=gpt-6-luna,gpt-6-luna)"
        ))
        .with_provider(NAME)
    };
    let mut out = EnvModels::default();
    for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        match entry.split_once('=') {
            None => {
                let model = clean_base_model(entry).ok_or_else(|| bad(entry, "empty model"))?;
                if out.default.is_some() {
                    return Err(bad(entry, "a second default model (an entry without '=')"));
                }
                out.default = Some(model);
            }
            Some((deployment, model)) => {
                let deployment = deployment.trim();
                if !crate::model::valid_deployment_name(deployment) {
                    return Err(bad(entry, "an invalid deployment name (1-64 characters from A-Z a-z 0-9 . _ -)"));
                }
                if model.contains('=') {
                    return Err(bad(entry, "more than one '='"));
                }
                let model = clean_base_model(model).ok_or_else(|| bad(entry, "an empty model"))?;
                if out.by_deployment.insert(deployment.to_string(), model).is_some() {
                    return Err(bad(entry, "a deployment listed twice"));
                }
            }
        }
    }
    Ok(out)
}

/// A deployment named after the model it runs (`gpt-6.1-sol`, any case) prices as that model.
fn inferred_base_model(deployment: &str) -> Option<String> {
    let model = deployment.trim().to_ascii_lowercase();
    openai::per_page_estimate(&model).is_some().then_some(model)
}

/// Check `AZURE_OPENAI_MODEL` without making a call, so a malformed value fails before a run
/// starts (estimates treat it as unpriced). `Ok` when it is unset.
pub fn check_env_model() -> Result<()> {
    env_base_model().map(|raw| parse_env_models(&raw)).transpose().map(drop)
}

/// Lowercase, trimmed, with an optional `openai/` prefix dropped; `None` when empty.
fn clean_base_model(m: &str) -> Option<String> {
    let m = m.trim().to_ascii_lowercase();
    let m = m.strip_prefix("openai/").unwrap_or(&m).trim().to_string();
    (!m.is_empty()).then_some(m)
}

/// Exact cost from token usage at the base model's OpenAI list price; `None` when it is unknown.
fn call_cost(base: Option<&str>, call: &Completion) -> Option<f64> {
    openai::provider_cost(base?, call.input_tokens, call.output_tokens)
}

/// Per-page estimate for `azure_openai/<deployment>` from its base model (the fallback in
/// [`crate::pricing::price_per_page`]); `None` for other models, an unknown base model or a
/// malformed `AZURE_OPENAI_MODEL`.
pub(crate) fn per_page_estimate(qualified: &str) -> Option<f64> {
    per_page_estimate_with_env(qualified, env_base_model().as_deref())
}

/// [`per_page_estimate`] with `AZURE_OPENAI_MODEL` given as `env` instead of read from the
/// process, for callers (and tests) that price a run under a setting of their own.
pub fn per_page_estimate_with_env(qualified: &str, env: Option<&str>) -> Option<f64> {
    let deployment = qualified.strip_prefix("azure_openai/")?;
    openai::per_page_estimate(&resolve_base_model(None, env, deployment).ok()??)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::types::BlockType;
    use serde_json::json;

    const PARSE_FIXTURE: &str = include_str!("../../tests/fixtures/azure_openai_responses_parse.json");

    fn pdf_request() -> DocumentRequest {
        DocumentRequest::from_bytes(bytes::Bytes::from_static(b"%PDF-1.7 fake"), "report.pdf")
            .model("azure_openai/Prod-Luna")
    }

    #[test]
    fn normalizes_parse_fixture() {
        let raw: Value = serde_json::from_str(PARSE_FIXTURE).unwrap();
        let text = openai::output_text_for(NAME, &raw).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let call = Completion::new(raw, data);
        assert_eq!(call.id, "resp_00000000000000000000000000000000");
        assert_eq!((call.input_tokens, call.output_tokens), (2840, 366));

        let cost = call_cost(Some("gpt-5.6-luna"), &call);
        let resp = vlm::parse_response(NAME, &[], &pdf_request(), "Prod-Luna", call);
        assert_eq!(resp.provider, NAME);
        assert_eq!(resp.pages.len(), 2);
        assert_eq!(resp.usage.pages, 2);
        assert!(resp.pages[0].markdown.starts_with("# Quarterly Report"));
        assert_eq!(resp.pages[0].blocks.len(), 1);
        assert_eq!(resp.pages[0].blocks[0].block_type, BlockType::Text);
        assert!(resp.pages[1].markdown.contains("| North | 1,200 | 1,350 |"));
        assert_eq!(resp.provider_job_id.as_deref(), Some("resp_00000000000000000000000000000000"));
        assert_eq!(resp.metadata["azure_openai_input_tokens"], 2840);
        assert!(resp.usage.provider_cost_usd.is_none(), "an empty price table prices nothing");
        // 2840 * $0.20/1M + 366 * $1.20/1M, the openai gpt-5.6-luna list price.
        assert!((cost.unwrap() - 0.0010072).abs() < 1e-9, "{cost:?}");
    }

    /// A redacted response from a live GlobalStandard deployment (gpt-5.6-luna, two-page PDF): it
    /// carries Azure's own `content_filters` block and a reasoning item before the message.
    const LIVE_FIXTURE: &str = include_str!("../../tests/fixtures/azure_openai_responses_parse_live.json");

    #[test]
    fn normalizes_a_live_response() {
        let raw: Value = serde_json::from_str(LIVE_FIXTURE).unwrap();
        assert!(raw["content_filters"].is_array(), "Azure adds content filter results");
        let text = openai::output_text_for(NAME, &raw).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let call = Completion::new(raw, data);
        assert_eq!((call.input_tokens, call.output_tokens), (6275, 736));
        let cost = call_cost(Some("gpt-5.6-luna"), &call);
        let resp = vlm::parse_response(NAME, &[], &pdf_request(), "gpt-5.6-luna", call);
        assert_eq!(resp.usage.pages, 2);
        assert!(resp.pages[0].markdown.contains("A Short History of the Harbor"), "{}", resp.pages[0].markdown);
        // 6275 * $0.20/1M + 736 * $1.20/1M.
        assert!((cost.unwrap() - 0.0021382).abs() < 1e-9, "{cost:?}");
    }

    #[test]
    fn only_a_known_base_model_picks_the_sampling_field() {
        let mut req = pdf_request();
        req.base_url = Some("https://res.openai.azure.com".into());
        // A fine-tune or a typo is not in the OpenAI price table: no temperature, no reasoning.
        assert_eq!(target(&req, "k", Some("my-finetune")).unwrap().sampling_model, None);
        assert_eq!(target(&req, "k", Some("gpt-5.6-luna")).unwrap().sampling_model, Some("gpt-5.6-luna"));
        assert_eq!(target(&req, "k", None).unwrap().sampling_model, None);
    }

    #[test]
    fn cost_is_unknown_without_a_known_base_model() {
        let raw: Value = serde_json::from_str(PARSE_FIXTURE).unwrap();
        let call = Completion::new(raw, json!({}));
        assert!(call_cost(None, &call).is_none());
        assert!(call_cost(Some("my-finetune"), &call).is_none());
        assert!(call_cost(Some("gpt-4.1-mini"), &call).is_some());
    }

    #[test]
    fn base_model_comes_from_provider_options_first() {
        let req = pdf_request().provider_options(json!({"base_model": " OpenAI/GPT-5.6-Luna "}));
        assert_eq!(base_model(&req, "Prod-Luna").unwrap().as_deref(), Some("gpt-5.6-luna"));
        let req = pdf_request().provider_options(json!({"base_model": "  "}));
        // A blank option counts as unset and falls back to the environment.
        if env_base_model().is_none() {
            assert_eq!(base_model(&req, "Prod-Luna").unwrap(), None);
        }
        assert_eq!(clean_base_model("gpt-4.1"), Some("gpt-4.1".into()));
        assert_eq!(clean_base_model(""), None);
    }

    #[test]
    fn a_deployment_named_after_its_model_is_priced_as_that_model() {
        assert_eq!(inferred_base_model("gpt-6.1-sol"), Some("gpt-6.1-sol".into()));
        assert_eq!(inferred_base_model("GPT-6.1-Terra"), Some("gpt-6.1-terra".into()));
        assert_eq!(inferred_base_model("Prod-Luna"), None, "not a model id");
        assert_eq!(inferred_base_model("gpt-unknown"), None, "not in the openai price table");
        assert_eq!(resolve_base_model(None, None, "GPT-6-Luna").unwrap().as_deref(), Some("gpt-6-luna"));
    }

    #[test]
    fn env_map_parses_entries_and_a_bare_default() {
        // Today's single model: the default for every deployment.
        let one = parse_env_models(" OpenAI/GPT-6-Luna ").unwrap();
        assert_eq!(one.default.as_deref(), Some("gpt-6-luna"));
        assert!(one.by_deployment.is_empty());
        assert_eq!(parse_env_models("  ").unwrap(), EnvModels::default());

        let map = parse_env_models("Sol-Prod=gpt-6.1-sol, terra = openai/GPT-6.1-Terra ,gpt-6-luna,").unwrap();
        assert_eq!(map.default.as_deref(), Some("gpt-6-luna"));
        assert_eq!(map.for_deployment("Sol-Prod").as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(map.for_deployment("terra").as_deref(), Some("gpt-6.1-terra"));
        // Deployment names keep their case: `sol-prod` is another deployment, so it gets the default.
        assert_eq!(map.for_deployment("sol-prod").as_deref(), Some("gpt-6-luna"));

        let no_default = parse_env_models("Sol-Prod=gpt-6.1-sol").unwrap();
        assert_eq!(no_default.for_deployment("Other"), None);
    }

    #[test]
    fn malformed_env_map_is_an_input_error() {
        for (raw, why) in [
            ("gpt-6-luna,gpt-6.1-sol", "second default"),
            ("=gpt-6-luna", "invalid deployment name"),
            ("bad name=gpt-6-luna", "invalid deployment name"),
            ("Sol-Prod=", "empty model"),
            ("Sol-Prod= openai/ ", "empty model"),
            ("Sol-Prod=gpt-6.1-sol=x", "more than one '='"),
            ("Sol-Prod=gpt-6.1-sol,Sol-Prod=gpt-6-luna", "listed twice"),
        ] {
            let e = parse_env_models(raw).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Input, "{raw}");
            assert!(e.message.starts_with("AZURE_OPENAI_MODEL:") && e.message.contains(why), "{raw}: {e}");
            assert!(
                resolve_base_model(Some("gpt-6-luna"), Some(raw), "Sol-Prod").is_err(),
                "checked with the option too"
            );
            assert!(per_page_estimate_with_env("azure_openai/Sol-Prod", Some(raw)).is_none(), "unpriced, no panic");
        }
    }

    #[test]
    fn base_model_precedence() {
        let env = Some("Sol-Prod=gpt-6.1-sol,gpt-6-luna");
        let r = |option, env, dep| resolve_base_model(option, env, dep).unwrap();
        // 1. The option wins over everything, even an unknown model.
        assert_eq!(r(Some("gpt-4.1"), env, "Sol-Prod").as_deref(), Some("gpt-4.1"));
        assert_eq!(r(Some("my-finetune"), env, "gpt-6.2-sol").as_deref(), Some("my-finetune"));
        // 2. The deployment's map entry wins over the bare default and the name.
        assert_eq!(r(None, env, "Sol-Prod").as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(r(None, Some("gpt-6.2-sol=gpt-6-luna"), "gpt-6.2-sol").as_deref(), Some("gpt-6-luna"));
        // 3. A deployment named after a model is priced as that model, even with a bare default.
        assert_eq!(r(None, env, "gpt-6.2-sol").as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(r(None, Some("Sol-Prod=gpt-6.1-sol"), "gpt-6.2-sol").as_deref(), Some("gpt-6.2-sol"));
        // 4. The bare default covers every other deployment.
        assert_eq!(r(None, Some("gpt-6-luna"), "Other").as_deref(), Some("gpt-6-luna"));
        assert_eq!(r(None, env, "Prod-Luna").as_deref(), Some("gpt-6-luna"));
        assert_eq!(r(None, None, "Prod-Luna"), None);
    }

    #[test]
    fn per_page_estimate_follows_the_base_model() {
        let round = |x: f64| (x * 1e6).round() / 1e6;
        let est = |env, q| per_page_estimate_with_env(q, env).map(round);
        // Same estimate as openai/gpt-5.6-luna in pricing.json.
        assert_eq!(est(Some("gpt-5.6-luna"), "azure_openai/Prod-Luna"), Some(0.00114));
        assert_eq!(
            est(Some("openai/gpt-6-luna"), "azure_openai/Prod-Luna"),
            Some(round(crate::pricing::price_per_page("openai/gpt-6-luna", Mode::Parse).unwrap()))
        );
        assert!(est(Some("unknown-model"), "azure_openai/Prod-Luna").is_none());
        assert!(est(None, "azure_openai/Prod-Luna").is_none());
        assert!(per_page_estimate_with_env("openai/gpt-5.6-luna", Some("gpt-5.6-luna")).is_none(), "only azure_openai");
    }

    #[test]
    fn estimate_and_cost_are_per_deployment() {
        let round = |x: f64| (x * 1e6).round() / 1e6;
        let openai = |m: &str| round(openai::per_page_estimate(m).unwrap());
        let env = Some("Sol=gpt-6.2-sol,Terra=gpt-6.1-terra,gpt-6-luna");
        let est = |q| per_page_estimate_with_env(q, env).map(round);
        assert_eq!(est("azure_openai/Sol"), Some(openai("gpt-6.2-sol")));
        assert_eq!(est("azure_openai/Terra"), Some(openai("gpt-6.1-terra")));
        assert_eq!(est("azure_openai/Anything"), Some(openai("gpt-6-luna")));
        assert_ne!(est("azure_openai/Sol"), est("azure_openai/Terra"));
        // Without the env var a deployment named after its model is still priced.
        assert_eq!(
            per_page_estimate_with_env("azure_openai/gpt-6.1-terra", None).map(round),
            Some(openai("gpt-6.1-terra"))
        );

        // Per-call cost uses the same base model.
        let raw: Value = serde_json::from_str(PARSE_FIXTURE).unwrap();
        let call = Completion::new(raw, json!({}));
        let cost = |dep| call_cost(resolve_base_model(None, env, dep).unwrap().as_deref(), &call);
        let (sol, terra) = (cost("Sol").unwrap(), cost("Terra").unwrap());
        assert!((sol - openai::provider_cost("gpt-6.2-sol", 2840, 366).unwrap()).abs() < 1e-12);
        assert!((terra - openai::provider_cost("gpt-6.1-terra", 2840, 366).unwrap()).abs() < 1e-12);
        assert!(sol != terra);
    }

    #[test]
    fn unpriced_deployment_has_no_list_price_without_the_env_var() {
        if std::env::var(ENV_MODEL).is_ok() {
            return; // the result depends on the environment then
        }
        assert!(crate::pricing::price_per_page("azure_openai/Prod-Luna", Mode::Parse).is_none());
        assert!(crate::pricing::estimate_cost("azure_openai/Prod-Luna", Mode::Extract, 3).is_none());
    }

    #[test]
    fn endpoint_forms_are_normalised() {
        for raw in [
            "https://my-res.openai.azure.com",
            "https://my-res.openai.azure.com/",
            "https://my-res.openai.azure.com/openai/v1",
            "https://my-res.openai.azure.com/openai/v1/",
            "https://my-res.openai.azure.com/openai",
            "  https://my-res.openai.azure.com//  ",
        ] {
            assert_eq!(normalize_endpoint(raw), "https://my-res.openai.azure.com", "{raw}");
        }
        assert_eq!(
            normalize_endpoint("https://my-res.cognitiveservices.azure.com/openai/v1/"),
            "https://my-res.cognitiveservices.azure.com"
        );
        let req = pdf_request().base_url("https://my-res.openai.azure.com/openai/v1/");
        let t = target(&req, "k", None).unwrap();
        assert_eq!(t.url, "https://my-res.openai.azure.com/openai/v1/responses");
        assert!(matches!(t.auth, Auth::Header("api-key", "k")));
        assert_eq!(t.private_options, &["base_model"]);
    }

    #[test]
    fn missing_endpoint_is_an_authentication_error() {
        if std::env::var(ENV_ENDPOINT).is_ok_and(|v| !v.trim().is_empty()) {
            return;
        }
        let e = resolve_endpoint(&pdf_request()).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Authentication);
        assert!(e.message.contains("AZURE_OPENAI_ENDPOINT"), "{e}");
    }

    #[test]
    fn body_sends_the_deployment_name_unchanged() {
        let req = pdf_request();
        let doc = json!({"type": "input_file", "filename": "report.pdf", "file_data": "data:application/pdf;base64,x"});
        let body = openai::build_body_for(
            NAME,
            &req,
            "Prod-Luna",
            Some("gpt-5.6-luna"),
            doc,
            "prompt",
            openai::PARSE_SCHEMA_NAME,
            vlm::pages_schema(),
        )
        .unwrap();
        assert_eq!(body["model"], "Prod-Luna");
        assert_eq!(body["input"][0]["content"][0]["type"], "input_file");
        assert_eq!(body["text"]["format"]["name"], "puffinparse_pages");
        assert_eq!(body["text"]["format"]["strict"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["reasoning"]["effort"], "low");
        assert!(body.get("temperature").is_none());

        // gpt-4.x base: temperature 0, no reasoning.
        let body =
            openai::build_body_for(NAME, &req, "dep", Some("gpt-4.1"), json!({}), "p", "s", json!({"type": "object"}))
                .unwrap();
        assert_eq!(body["temperature"], 0);
        assert!(body.get("reasoning").is_none());

        // Unknown base: neither field, since each model family rejects the other's.
        let body =
            openai::build_body_for(NAME, &req, "dep", None, json!({}), "p", "s", json!({"type": "object"})).unwrap();
        assert!(body.get("temperature").is_none() && body.get("reasoning").is_none(), "{body}");

        let bad = pdf_request().provider_options(json!([1]));
        let e = openai::build_body_for(NAME, &bad, "dep", None, json!({}), "p", "s", json!({})).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Input);
        assert!(e.message.starts_with("azure_openai:"), "{e}");
    }

    #[test]
    fn placeholder_and_invalid_names_are_rejected_before_any_call() {
        let e = check_deployment(crate::model::DEPLOYMENT_PLACEHOLDER).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Input);
        assert!(e.message.contains("azure_openai/<deployment-name>"), "{e}");
        assert!(check_deployment("Prod-Luna").is_ok());
    }

    #[test]
    fn errors_use_the_openai_envelope() {
        let body = r#"{"error":{"code":"DeploymentNotFound","message":"The API deployment for this resource does not exist."}}"#;
        let e = Error::from_http(NAME, 404, body);
        assert_eq!(e.kind, ErrorKind::BadRequest);
        assert!(e.message.contains("deployment for this resource does not exist"), "{e}");
        assert_eq!(Error::from_http(NAME, 401, body).kind, ErrorKind::Authentication);
        assert_eq!(Error::from_http(NAME, 429, body).kind, ErrorKind::RateLimit);
    }

    // ---- loopback transport ------------------------------------------------------------------------

    #[tokio::test]
    async fn posts_to_the_v1_responses_path_with_the_api_key_header() {
        let (base, captured) = crate::testutil::serve(vec![(200, PARSE_FIXTURE.to_string())]).await;
        let req = pdf_request()
            .base_url(format!("{base}/openai/v1/"))
            .api_key("secret-test-key")
            .provider_options(json!({"base_model": "gpt-5.6-luna", "max_output_tokens": 4096}));
        let resp = AzureOpenAi.parse(&req, "Prod-Luna").await.unwrap();
        assert_eq!(resp.pages.len(), 2);
        assert!((resp.usage.provider_cost_usd.unwrap() - 0.0010072).abs() < 1e-9);

        let seen = captured.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].route(), "POST /openai/v1/responses");
        assert_eq!(seen[0].header("api-key").as_deref(), Some("secret-test-key"));
        assert!(seen[0].header("authorization").is_none(), "no bearer token: {}", seen[0].headers);
        let sent: Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(sent["model"], "Prod-Luna", "the deployment name, case kept");
        assert_eq!(sent["max_output_tokens"], 4096, "other provider_options pass through");
        assert!(sent.get("base_model").is_none(), "base_model is PuffinParse's own option");
        assert_eq!(sent["reasoning"]["effort"], "low");
        assert_eq!(sent["input"][0]["content"][0]["type"], "input_file");
        assert!(sent["input"][0]["content"][0]["file_data"]
            .as_str()
            .unwrap()
            .starts_with("data:application/pdf;base64,"));
    }

    #[tokio::test]
    async fn a_deployment_named_after_its_model_is_costed_without_a_base_model() {
        if env_base_model().is_some() {
            return; // the environment's default would win over the name
        }
        let (base, captured) = crate::testutil::serve(vec![(200, PARSE_FIXTURE.to_string())]).await;
        let req = pdf_request().base_url(base).api_key("k");
        let resp = AzureOpenAi.parse(&req, "GPT-6.1-Terra").await.unwrap();
        let expected = openai::provider_cost("gpt-6.1-terra", 2840, 366).unwrap();
        assert!((resp.usage.provider_cost_usd.unwrap() - expected).abs() < 1e-12);
        let sent: Value = serde_json::from_str(&captured.lock().unwrap()[0].body).unwrap();
        assert_eq!(sent["model"], "GPT-6.1-Terra", "the deployment name, case kept");
        assert_eq!(sent["reasoning"]["effort"], "low", "a known reasoning model");
    }

    #[tokio::test]
    async fn extract_goes_through_the_same_call() {
        let answer = json!({
            "id": "resp_00000000000000000000000000000001",
            "status": "completed",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "{\"title\":\"Quarterly Report\"}"}]}],
            "usage": {"input_tokens": 1000, "output_tokens": 20},
        });
        let (base, captured) = crate::testutil::serve(vec![(200, answer.to_string())]).await;
        let schema = json!({"type": "object", "properties": {"title": {"type": ["string", "null"]}}});
        let req = ExtractRequest::new(pdf_request().base_url(base).api_key("k"), schema);
        let resp = AzureOpenAi.extract(&req, "extractor").await.unwrap();
        assert_eq!(resp.data["title"], "Quarterly Report");
        assert_eq!(resp.provider_job_id.as_deref(), Some("resp_00000000000000000000000000000001"));
        let sent: Value = serde_json::from_str(&captured.lock().unwrap()[0].body).unwrap();
        assert_eq!(sent["model"], "extractor");
        assert_eq!(sent["text"]["format"]["name"], "puffinparse_extraction");
        assert_eq!(sent["text"]["format"]["schema"]["additionalProperties"], false, "strict schema");
    }

    #[tokio::test]
    async fn provider_errors_keep_their_message() {
        let err = r#"{"error":{"code":"DeploymentNotFound","message":"The API deployment for this resource does not exist."}}"#;
        let (base, _) = crate::testutil::serve(vec![(404, err.into())]).await;
        let req = pdf_request().base_url(base).api_key("k").max_retries(0);
        let e = AzureOpenAi.parse(&req, "missing").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::BadRequest);
        assert!(e.message.contains("does not exist"), "{e}");
    }

    #[tokio::test]
    async fn placeholder_model_fails_without_a_request() {
        let req = pdf_request().base_url("http://127.0.0.1:9").api_key("k");
        let e = AzureOpenAi.parse(&req, crate::model::DEPLOYMENT_PLACEHOLDER).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Input);
    }

    // ---- live (opt-in) -------------------------------------------------------------------------------

    const SAMPLE: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../benchmark/datasets/synthetic-v1/docs/multipage_001.pdf");

    /// `AZURE_OPENAI_DEPLOYMENT` names the deployment to call; set `AZURE_OPENAI_MODEL` too to
    /// check the cost.
    #[tokio::test]
    #[ignore = "needs AZURE_OPENAI_API_KEY, AZURE_OPENAI_ENDPOINT and network"]
    async fn azure_openai_parse_live() {
        for var in [ENV_KEY, ENV_ENDPOINT, "AZURE_OPENAI_DEPLOYMENT"] {
            if std::env::var(var).map(|v| v.trim().is_empty()).unwrap_or(true) {
                eprintln!("skipping azure_openai live test: {var} not set");
                return;
            }
        }
        let deployment = std::env::var("AZURE_OPENAI_DEPLOYMENT").unwrap();
        let resp = crate::parse(
            DocumentRequest::from_path(SAMPLE).model(format!("azure_openai/{}", deployment.trim())).timeout_secs(240.0),
        )
        .await
        .expect("parse succeeds");
        assert_eq!(resp.usage.pages, 2);
        assert!(!resp.markdown.trim().is_empty());
        if std::env::var(ENV_MODEL).is_ok() {
            assert!(resp.cost_usd.unwrap_or(0.0) > 0.0);
        }
    }
}
