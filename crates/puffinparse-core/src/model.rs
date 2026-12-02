//! Model-string parsing (`"<provider>/<model>"`) and the provider registry.

use crate::error::{Error, Result};
use crate::types::Mode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelInfo {
    pub provider: &'static str,
    pub model: &'static str,
    pub description: &'static str,
    /// Default model for its provider **within each mode it supports**.
    pub default: bool,
    /// Modes this model can serve. Providers can only be swapped within a mode.
    pub modes: &'static [Mode],
}

impl ModelInfo {
    pub fn qualified(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    pub fn supports(&self, mode: Mode) -> bool {
        self.modes.contains(&mode)
    }
}

/// Shorthand for the common "layout parse, and plain text derived from it" pair.
pub const PARSE_OCR: &[Mode] = &[Mode::Parse, Mode::Ocr];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub name: &'static str,
    pub display_name: &'static str,
    /// Environment variable holding the API key. Empty for self-hosted engines that need none;
    /// for a self-hosted server with *optional* auth (Docling) it names that optional key.
    pub env_var: &'static str,
    pub base_url: &'static str,
    pub docs: &'static str,
    pub models: &'static [ModelInfo],
}

/// Providers that run on the caller's machine or their own server: no API key is required and
/// the per-page price is 0. Kept as a list (rather than a field on every entry) so adding one
/// does not touch the hosted providers' registry entries.
pub const SELF_HOSTED: &[&str] = &["tesseract", "docling", "paddleocr", "vllm"];

/// Providers whose model part is a name the caller chose (an Azure OpenAI deployment) rather
/// than an id from the registry. Any valid name is accepted with its case kept (see
/// [`valid_deployment_name`]); the registry holds one [`DEPLOYMENT_PLACEHOLDER`] entry so the
/// provider still shows up in listings.
pub const DEPLOYMENT_PROVIDERS: &[&str] = &["azure_openai"];

/// The registry model that stands for "your deployment name" (listing and docs only).
pub const DEPLOYMENT_PLACEHOLDER: &str = "<deployment>";

/// Longest deployment name accepted.
pub const MAX_DEPLOYMENT_NAME_LEN: usize = 64;

/// A deployment name: 1 to 64 characters from `A-Z a-z 0-9 . _ -`.
pub fn valid_deployment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_DEPLOYMENT_NAME_LEN
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl ProviderInfo {
    /// `true` for local / self-hosted engines (see [`SELF_HOSTED`]).
    pub fn self_hosted(&self) -> bool {
        SELF_HOSTED.contains(&self.name)
    }

    /// Whether calls need an API key from [`Self::env_var`].
    pub fn key_required(&self) -> bool {
        !self.self_hosted() && !self.env_var.is_empty()
    }
}

// Serialized by hand so the derived `self_hosted` flag travels with the registry (Python
// `providers()`, CLI JSON) without a field on every entry.
impl Serialize for ProviderInfo {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("ProviderInfo", 7)?;
        st.serialize_field("name", self.name)?;
        st.serialize_field("display_name", self.display_name)?;
        st.serialize_field("env_var", self.env_var)?;
        st.serialize_field("base_url", self.base_url)?;
        st.serialize_field("docs", self.docs)?;
        st.serialize_field("self_hosted", &self.self_hosted())?;
        st.serialize_field("models", self.models)?;
        st.end()
    }
}

pub const PROVIDERS: &[ProviderInfo] = &[
    ProviderInfo {
        name: "reducto",
        display_name: "Reducto",
        env_var: "REDUCTO_API_KEY",
        base_url: "https://platform.reducto.ai",
        docs: "https://docs.reducto.ai",
        models: &[
            ModelInfo {
                provider: "reducto",
                model: "standard",
                description: "Reducto Parse, legacy model (settings.model=legacy)",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "reducto",
                model: "r-1",
                description: "Reducto Parse with settings.model=r-1 (newest model, cheaper)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "reducto",
                model: "r-1-mini",
                description: "Reducto Parse with settings.model=r-1-mini (cheapest, $1/1k pages)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "reducto",
                model: "agentic",
                description: "Reducto Parse, legacy model with agentic text+table enhancement (2x cost)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "reducto",
                model: "extract",
                description: "Reducto Extract: POST /extract with a JSON schema (legacy parse), citations on request",
                default: true,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "reducto",
                model: "deep_extract",
                description: "Reducto Deep Extract (settings.deep_extract = true) for long or complex documents",
                default: false,
                modes: &[Mode::Extract],
            },
        ],
    },
    ProviderInfo {
        name: "extend",
        display_name: "Extend",
        env_var: "EXTEND_API_KEY",
        base_url: "https://api.extend.ai",
        docs: "https://docs.extend.ai",
        models: &[
            ModelInfo {
                provider: "extend",
                model: "parse_performance",
                description: "Extend engine=parse_performance (highest accuracy)",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "extend",
                model: "parse_light",
                description: "Extend engine=parse_light (fast, cheap, digital-native docs)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "extend",
                model: "parse_auto",
                description: "Extend engine=parse_auto (picks light or performance per page)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "extend",
                model: "extraction_performance",
                description: "Extend Extract, baseProcessor=extraction_performance (runs parse_performance)",
                default: true,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "extend",
                model: "extraction_light",
                description: "Extend Extract, baseProcessor=extraction_light (runs parse_light)",
                default: false,
                modes: &[Mode::Extract],
            },
        ],
    },
    ProviderInfo {
        name: "llamaparse",
        display_name: "LlamaParse (LlamaCloud)",
        env_var: "LLAMA_API_KEY",
        base_url: "https://api.cloud.llamaindex.ai",
        docs: "https://developers.llamaindex.ai/llamaparse",
        models: &[
            ModelInfo {
                provider: "llamaparse",
                model: "fast",
                description: "LlamaParse tier=fast (text extraction, no OCR of images)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "llamaparse",
                model: "cost_effective",
                description: "LlamaParse tier=cost_effective",
                default: true,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "llamaparse",
                model: "agentic",
                description: "LlamaParse tier=agentic",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "llamaparse",
                model: "agentic_plus",
                description: "LlamaParse tier=agentic_plus (highest accuracy)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "llamaparse",
                model: "turbo",
                description: "LlamaExtract tier=turbo (extract only; no separate parse charge)",
                default: false,
                modes: &[Mode::Extract],
            },
        ],
    },
    ProviderInfo {
        name: "mistral",
        display_name: "Mistral Document AI",
        env_var: "MISTRAL_API_KEY",
        base_url: "https://api.mistral.ai",
        docs: "https://docs.mistral.ai/capabilities/OCR/basic_ocr",
        models: &[
            ModelInfo {
                provider: "mistral",
                model: "ocr-latest",
                description: "Mistral OCR, latest alias (mistral-ocr-latest; currently OCR 4.1, as is mistral-ocr-4)",
                default: true,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "mistral",
                model: "ocr-4-1",
                description: "Mistral OCR 4.1 pinned (mistral-ocr-4-1; blocks + block confidence scores)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "mistral",
                model: "ocr-2512",
                description: "Mistral OCR 3 pinned (mistral-ocr-2512; cheaper, no paragraph blocks)",
                default: false,
                modes: Mode::ALL,
            },
        ],
    },
    ProviderInfo {
        name: "azure",
        display_name: "Azure AI Document Intelligence",
        env_var: "AZURE_DOCUMENT_INTELLIGENCE_KEY",
        // Display only: Azure endpoints are per resource. The provider reads the real endpoint from
        // AZURE_DOCUMENT_INTELLIGENCE_ENDPOINT, or `base_url` on the request, and errors without one.
        base_url: "https://<resource>.cognitiveservices.azure.com",
        docs: "https://learn.microsoft.com/azure/ai-services/document-intelligence/",
        models: &[
            ModelInfo {
                provider: "azure",
                model: "read",
                description: "Azure prebuilt-read: native OCR, words/lines with confidence (cheapest)",
                default: true,
                modes: &[Mode::Ocr],
            },
            ModelInfo {
                provider: "azure",
                model: "layout",
                description: "Azure prebuilt-layout: markdown, paragraphs with roles, tables, polygons",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "azure",
                model: "invoice",
                description: "Azure prebuilt-invoice: fixed invoice schema",
                default: true,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "azure",
                model: "receipt",
                description: "Azure prebuilt-receipt: fixed receipt schema",
                default: false,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "azure",
                model: "id_document",
                description: "Azure prebuilt-idDocument: fixed ID document schema",
                default: false,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "azure",
                model: "tax_us_w2",
                description: "Azure prebuilt-tax.us.w2: fixed W-2 schema",
                default: false,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "azure",
                model: "custom",
                description: "Azure custom model, id via provider_options.model_id",
                default: false,
                modes: Mode::ALL,
            },
        ],
    },
    ProviderInfo {
        name: "textract",
        display_name: "AWS Textract",
        // Also reads AWS_SECRET_ACCESS_KEY (required), AWS_SESSION_TOKEN (optional),
        // AWS_REGION / AWS_DEFAULT_REGION (default us-east-1). `api_key` overrides the key id only.
        env_var: "AWS_ACCESS_KEY_ID",
        base_url: "https://textract.us-east-1.amazonaws.com",
        docs: "https://docs.aws.amazon.com/textract/latest/dg/what-is.html",
        models: &[
            ModelInfo {
                provider: "textract",
                model: "detect-text",
                description: "Textract DetectDocumentText: raw OCR, lines + words with boxes (cheapest)",
                default: true,
                modes: &[Mode::Ocr],
            },
            ModelInfo {
                provider: "textract",
                model: "layout",
                description: "Textract AnalyzeDocument LAYOUT + TABLES: reading-order markdown + tables",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "textract",
                model: "queries",
                description: "Textract AnalyzeDocument QUERIES: one natural-language query per schema field",
                default: true,
                modes: &[Mode::Extract],
            },
            ModelInfo {
                provider: "textract",
                model: "forms",
                description: "Textract AnalyzeDocument FORMS: key-value pairs matched to schema fields",
                default: false,
                modes: &[Mode::Extract],
            },
        ],
    },
    ProviderInfo {
        name: "gemini",
        display_name: "Google Gemini",
        env_var: "GEMINI_API_KEY",
        base_url: "https://generativelanguage.googleapis.com",
        docs: "https://aistudio.google.com/docs",
        models: &[
            ModelInfo {
                provider: "gemini",
                model: "4-hydrogen",
                description: "Gemini 4 Hydrogen: vision-LLM transcription, the default (default thinking level high, billed as output)",
                default: true,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "4-hydrogen-low",
                description: "Gemini 4 Hydrogen with thinkingConfig.thinkingLevel=low (cheaper, faster transcription)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "4-neon",
                description: "Gemini 4 Neon: premium tier, the most expensive Gemini",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "3.8-flash",
                description: "Gemini 3.8 Flash (introductory pricing; doubles to $1.50/$7.50 per 1M on 2027-01-01)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "3.8-flash-low",
                description: "Gemini 3.8 Flash with thinkingConfig.thinkingLevel=low (cheaper, faster transcription)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "3.6-flash",
                description: "Gemini 3.6 Flash (introductory pricing; doubles to $1.50/$7.50 per 1M on 2027-01-01)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "3.5-flash-lite",
                description: "Gemini 3.5 Flash-Lite: low-latency 3.x tier (GA 2026-07-21)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "3-flash-preview",
                description: "Gemini 3 Flash preview (gemini-3-flash-preview; PDF and image input)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "2.5-flash",
                description: "Gemini 2.5 Flash, deprecated: Google routes it to gemini-3.5-flash-lite since 2026-12-01",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "2.5-pro",
                description: "Gemini 2.5 Pro, deprecated: Google routes it to gemini-3.8-flash",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "3.5-flash",
                description: "Gemini 3.5 Flash, deprecated 2026-10-08: Google routes it to gemini-3.6-flash",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "gemini",
                model: "2.5-flash-lite",
                description: "Gemini 2.5 Flash-Lite: cheapest; not available to new API users",
                default: false,
                modes: Mode::ALL,
            },
        ],
    },
    ProviderInfo {
        name: "openai",
        display_name: "OpenAI",
        env_var: "OPENAI_API_KEY",
        base_url: "https://api.openai.com",
        docs: "https://developers.openai.com/api/docs",
        models: &[
            ModelInfo {
                provider: "openai",
                model: "gpt-6-luna",
                description: "OpenAI Responses API, gpt-6-luna (cheapest GPT-6, image and PDF input)",
                default: true,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-6.1-terra",
                description: "OpenAI Responses API, gpt-6.1-terra (fast, efficient)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-6.2-sol",
                description: "OpenAI Responses API, gpt-6.2-sol (everyday flagship)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-6.2-astra",
                description: "OpenAI Responses API, gpt-6.2-astra (most capable GPT)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-6-astra",
                description: "OpenAI Responses API, gpt-6-astra (previous GPT-6 flagship, most expensive)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-5.6-luna",
                description: "OpenAI Responses API, gpt-5.6-luna (GPT-5.6 small tier)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-5.6-terra",
                description: "OpenAI Responses API, gpt-5.6-terra (balanced capability/price)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "openai",
                model: "gpt-5.6-sol",
                description: "OpenAI Responses API, gpt-5.6-sol (flagship GPT-5.6)",
                default: false,
                modes: Mode::ALL,
            },
        ],
    },
    ProviderInfo {
        name: "azure_openai",
        display_name: "Azure OpenAI",
        // Also reads AZURE_OPENAI_ENDPOINT (required) and AZURE_OPENAI_MODEL (optional, for pricing; one
        // model or deployment=model pairs).
        env_var: "AZURE_OPENAI_API_KEY",
        // Display only: endpoints are per resource; the provider errors without one.
        base_url: "https://<resource>.openai.azure.com",
        docs: "https://learn.microsoft.com/azure/ai-foundry/openai/how-to/responses",
        // The model part is the caller's own deployment name (see DEPLOYMENT_PROVIDERS); this
        // placeholder entry exists for listings and docs only.
        models: &[ModelInfo {
            provider: "azure_openai",
            model: "<deployment>",
            description: "Your Azure OpenAI deployment (Responses API); write azure_openai/<deployment-name>",
            default: true,
            modes: Mode::ALL,
        }],
    },
    ProviderInfo {
        name: "anthropic",
        display_name: "Anthropic (Claude)",
        env_var: "ANTHROPIC_API_KEY",
        base_url: "https://api.anthropic.com",
        docs: "https://platform.claude.com/docs",
        models: &[
            ModelInfo {
                provider: "anthropic",
                model: "claude-sonnet-5-5",
                description: "Claude Messages API, claude-sonnet-5-5 (balanced vision transcription; tool_choice auto)",
                default: true,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "anthropic",
                model: "claude-sonnet-5",
                description: "Claude Messages API, claude-sonnet-5 (previous Sonnet, same price as Sonnet 5.5)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "anthropic",
                model: "claude-haiku-4-5",
                description: "Claude Messages API, claude-haiku-4-5 (cheapest, 200K context)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "anthropic",
                model: "claude-opus-5",
                description: "Claude Messages API, claude-opus-5",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "anthropic",
                model: "claude-opus-5-5",
                description: "Claude Messages API, claude-opus-5-5 (current Opus; tool_choice auto, no forced tool)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "anthropic",
                model: "claude-haiku-5-5",
                description: "Claude Messages API, claude-haiku-5-5 (cheapest Claude, 1M context)",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "anthropic",
                model: "claude-fable-5-2",
                description: "Claude Messages API, claude-fable-5-2 (most capable Claude; tool_choice auto; requires 30-day retention)",
                default: false,
                modes: Mode::ALL,
            },
        ],
    },
    ProviderInfo {
        name: "mathpix",
        display_name: "Mathpix",
        // Also requires MATHPIX_APP_ID (read by the provider, or provider_options.app_id).
        env_var: "MATHPIX_APP_KEY",
        base_url: "https://api.mathpix.com",
        docs: "https://docs.mathpix.com",
        models: &[
            ModelInfo {
                provider: "mathpix",
                model: "pdf",
                description: "Mathpix v3/pdf document OCR (image inputs auto-routed to v3/text); MMD + line polygons",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "mathpix",
                model: "text",
                description: "Mathpix v3/text single-image OCR (line + word polygons, per-image billing)",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
    ProviderInfo {
        name: "datalab",
        display_name: "Datalab (Marker)",
        env_var: "DATALAB_API_KEY",
        base_url: "https://www.datalab.to",
        docs: "https://documentation.datalab.to",
        models: &[
            ModelInfo {
                provider: "datalab",
                model: "lite",
                description: "Datalab Convert mode=lite (text layer only, no images or LLM; cheapest)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "datalab",
                model: "fast",
                description: "Datalab Convert mode=fast (lowest latency, digital-native documents)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "datalab",
                model: "balanced",
                description: "Datalab Convert mode=balanced (Datalab's recommended default)",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "datalab",
                model: "accurate",
                description: "Datalab Convert mode=accurate (scans, dense layouts, complex tables)",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
    ProviderInfo {
        name: "unstructured",
        display_name: "Unstructured",
        env_var: "UNSTRUCTURED_API_KEY",
        base_url: "https://api.unstructuredapp.io",
        docs: "https://docs.unstructured.io/api-reference/legacy-api/partition/overview",
        models: &[
            ModelInfo {
                provider: "unstructured",
                model: "hi_res",
                description: "Unstructured strategy=hi_res (layout model + OCR; coordinates, table HTML, confidence)",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "unstructured",
                model: "fast",
                description: "Unstructured strategy=fast (text-layer extraction, no OCR, rejects images)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "unstructured",
                model: "auto",
                description: "Unstructured strategy=auto (routes each page to fast / hi_res / VLM)",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
    ProviderInfo {
        name: "upstage",
        display_name: "Upstage Document Parse",
        env_var: "UPSTAGE_API_KEY",
        base_url: "https://api.upstage.ai",
        docs: "https://console.upstage.ai/docs/capabilities/document-digitization/document-parsing",
        models: &[
            ModelInfo {
                provider: "upstage",
                model: "document-parse",
                description: "Upstage Document Parse (layout to HTML/Markdown; 100 pages sync, 2000 async)",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "upstage",
                model: "document-parse-nightly",
                description: "Upstage Document Parse nightly build (unverified: not on Upstage's model pages; may change without notice)",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
    ProviderInfo {
        name: "landingai",
        display_name: "Landing AI (Agentic Document Extraction)",
        env_var: "LANDINGAI_API_KEY",
        base_url: "https://api.va.landing.ai",
        docs: "https://docs.landing.ai/ade/ade-overview",
        models: &[ModelInfo {
            provider: "landingai",
            model: "dpt-2",
            description: "Landing AI ADE DPT-2; extract runs parse then /v1/ade/extract with the JSON schema",
            default: true,
            modes: Mode::ALL,
        }],
    },
    ProviderInfo {
        name: "google_documentai",
        display_name: "Google Cloud Document AI",
        // Also reads GOOGLE_DOCUMENTAI_PROJECT, GOOGLE_DOCUMENTAI_LOCATION and GOOGLE_DOCUMENTAI_PROCESSOR_ID.
        env_var: "GOOGLE_DOCUMENTAI_ACCESS_TOKEN",
        base_url: "https://{location}-documentai.googleapis.com",
        docs: "https://cloud.google.com/document-ai/docs",
        models: &[
            ModelInfo {
                provider: "google_documentai",
                model: "ocr",
                description: "Document OCR processor: native text + word boxes (processor id from config)",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "google_documentai",
                model: "layout",
                description: "Layout Parser processor: documentLayout blocks (headings, tables, lists)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "google_documentai",
                model: "form",
                description: "Form Parser processor: paragraphs + tables, entities as extraction",
                default: false,
                modes: Mode::ALL,
            },
            ModelInfo {
                provider: "google_documentai",
                model: "prebuilt",
                description: "Prebuilt or custom extractor (invoice, W2, ...): entities as extraction",
                default: false,
                modes: Mode::ALL,
            },
        ],
    },
    ProviderInfo {
        name: "opendocrouter",
        display_name: "OpenDocRouter",
        env_var: "OPEN_DOC_ROUTER_API_KEY",
        base_url: "https://www.opendocrouter.ai",
        docs: "https://www.opendocrouter.ai/docs",
        // Model ids are the router's own vendor-qualified ids: `opendocrouter/<vendor>/<model>`.
        models: &[
            ModelInfo {
                provider: "opendocrouter",
                model: "google/gemini-3.8-flash-low",
                description: "Gemini 3.8 Flash (low thinking) via OpenDocRouter; the router's quickstart model",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "google/gemini-3-flash",
                description: "Gemini 3 Flash via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "anthropic/claude-opus-5-5",
                description: "Claude Opus 5.5 via OpenDocRouter (frontier, most expensive)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "anthropic/claude-haiku-5-5",
                description: "Claude Haiku 5.5 via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "openai/gpt-5.6-terra",
                description: "GPT-5.6 Terra via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "openai/gpt-6-luna",
                description: "GPT-6 Luna via OpenDocRouter (cheapest frontier model)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "infly/infinity-parser2-flash",
                description: "Infinity-Parser2-Flash (open OCR model hosted by OpenDocRouter)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "opendatalab/mineru2.5-pro",
                description: "MinerU2.5-Pro (open OCR model hosted by OpenDocRouter)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "xingchen-agi/teleocr",
                description: "TeleOCR (open OCR model hosted by OpenDocRouter)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "rednote-hilab/dots.mocr",
                description: "dots.mocr (open OCR model hosted by OpenDocRouter)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "paddlepaddle/paddleocr-vl-1.6",
                description: "PaddleOCR-VL-1.6 (open OCR model hosted by OpenDocRouter)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "google/gemini-4-argon",
                description: "Gemini 4 Argon via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "meta/muse-spark-1.3-minimal",
                description: "Muse Spark 1.3 (minimal reasoning) via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "meta/muse-wonder-1.0-minimal",
                description: "Muse Wonder 1.0 (minimal reasoning) via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "mistral/mistral-ocr-4-1",
                description: "Mistral OCR 4.1 via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "mistral/mistral-ocr-4-1-annotations",
                description: "Mistral OCR 4.1 with annotations via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "llamaindex/ocria-1",
                description: "OCRia-1 (LlamaIndex) via OpenDocRouter",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "lightonai/lightonocr-3-1b",
                description: "LightOnOCR-3-1B (open OCR model hosted by OpenDocRouter; cold starts)",
                default: false,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "opendocrouter",
                model: "nvidia/nemotron-3.5-parse",
                description: "Nemotron 3.5 Parse (open OCR model hosted by OpenDocRouter; cold starts)",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
    ProviderInfo {
        name: "tesseract",
        display_name: "Tesseract (local)",
        // Local binary: no key. TESSERACT_CMD / PDFTOPPM_CMD override the binaries.
        env_var: "",
        base_url: "",
        docs: "https://tesseract-ocr.github.io/tessdoc/",
        models: &[ModelInfo {
            provider: "tesseract",
            model: "default",
            description: "Tesseract 5 via the local `tesseract` binary (PDFs via pdftoppm); free, no layout model",
            default: true,
            modes: &[Mode::Ocr, Mode::Parse],
        }],
    },
    ProviderInfo {
        name: "docling",
        display_name: "Docling (docling-serve, self-hosted)",
        // Optional: only when the server runs with DOCLING_SERVE_API_KEY. Base URL: DOCLING_BASE_URL.
        env_var: "DOCLING_API_KEY",
        base_url: "http://localhost:5001",
        docs: "https://github.com/docling-project/docling-serve",
        models: &[ModelInfo {
            provider: "docling",
            model: "default",
            description: "Docling standard pipeline on your docling-serve (layout, tables, OCR); free, self-hosted",
            default: true,
            modes: PARSE_OCR,
        }],
    },
    ProviderInfo {
        name: "paddleocr",
        display_name: "PaddleOCR (PaddleX serving, self-hosted)",
        // No key. PADDLEOCR_BASE_URL (OCR pipeline), PADDLEOCR_PARSE_BASE_URL (PP-StructureV3),
        // PADDLEOCR_VL_BASE_URL (PaddleOCR-VL pipeline).
        env_var: "",
        base_url: "http://localhost:8080",
        docs: "https://www.paddleocr.ai/latest/en/version3.x/deployment/serving.html",
        models: &[
            ModelInfo {
                provider: "paddleocr",
                model: "default",
                description: "PaddleOCR 3 serving: OCR pipeline for ocr, PP-StructureV3 for parse; free, self-hosted",
                default: true,
                modes: &[Mode::Ocr, Mode::Parse],
            },
            ModelInfo {
                provider: "paddleocr",
                model: "vl",
                description: "PaddleOCR-VL pipeline serving (PaddleOCR-VL-1.6 by default): layout + 0.9B VLM; free, self-hosted",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
    ProviderInfo {
        name: "vllm",
        display_name: "vLLM (OpenAI-compatible server, self-hosted)",
        // Optional: only when the server runs with `--api-key`. Base URL: VLLM_BASE_URL.
        env_var: "VLLM_API_KEY",
        base_url: "http://localhost:8000",
        docs: "https://docs.vllm.ai/en/latest/serving/openai_compatible_server.html",
        models: &[
            ModelInfo {
                provider: "vllm",
                model: "infinity-parser2-flash",
                description: "infly/Infinity-Parser2-Flash on your vLLM: page images, doc2json layout with boxes; free, self-hosted",
                default: true,
                modes: PARSE_OCR,
            },
            ModelInfo {
                provider: "vllm",
                model: "dots.mocr",
                description: "dots-studio/dots.mocr on your vLLM: page images, layout JSON with boxes; free, self-hosted",
                default: false,
                modes: PARSE_OCR,
            },
        ],
    },
];

/// A parsed, validated model reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl ModelRef {
    /// Parse `"provider/model"` or `"provider"` (→ default model) without checking modes.
    /// Aliases: `llama`, `llama_parse`, `llamacloud` → `llamaparse`.
    pub fn parse(s: &str) -> Result<Self> {
        Self::resolve(s, None)
    }

    /// Parse and require that the model supports `mode`. A bare provider name resolves to the
    /// provider's default model **for that mode**.
    pub fn parse_for(s: &str, mode: Mode) -> Result<Self> {
        Self::resolve(s, Some(mode))
    }

    fn resolve(s: &str, mode: Option<Mode>) -> Result<Self> {
        let s = s.trim();
        if s.is_empty() {
            return Err(Error::unsupported_model("model must not be empty"));
        }
        // `raw_model` keeps the caller's case for deployment names (see DEPLOYMENT_PROVIDERS).
        let (prov, raw_model) = match s.split_once('/') {
            Some((p, m)) => (p.trim().to_ascii_lowercase(), Some(m.trim())),
            None => (s.to_ascii_lowercase(), None),
        };
        let model = raw_model.map(str::to_ascii_lowercase);
        let prov = match prov.as_str() {
            "llama" | "llama_parse" | "llama-parse" | "llamacloud" | "llama_cloud" => "llamaparse".to_string(),
            "gpt" | "oai" => "openai".to_string(),
            "aoai" | "azure-openai" | "azureopenai" => "azure_openai".to_string(),
            "claude" => "anthropic".to_string(),
            "googledocumentai" | "google-documentai" | "docai" | "documentai" => "google_documentai".to_string(),
            "landing" | "landing_ai" | "landing-ai" | "ade" => "landingai".to_string(),
            "paddle" | "paddle_ocr" | "paddle-ocr" | "paddlex" => "paddleocr".to_string(),
            "docling_serve" | "docling-serve" => "docling".to_string(),
            "odr" | "open_doc_router" | "open-doc-router" => "opendocrouter".to_string(),
            "vllm-server" | "vllm_server" | "openai-compatible" | "openai_compatible" => "vllm".to_string(),
            other => other.to_string(),
        };
        let info = provider_info(&prov).ok_or_else(|| {
            Error::unsupported_model(format!(
                "unknown provider '{prov}'. Known providers: {}",
                PROVIDERS.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")
            ))
        })?;
        let model = match model {
            Some(m) if DEPLOYMENT_PROVIDERS.contains(&info.name) && !info.models.iter().any(|mi| mi.model == m) => {
                // A deployment name: any valid name, case preserved. Every deployment serves every
                // mode the provider does, so there is no per-model mode check.
                let name = raw_model.unwrap_or_default();
                if !valid_deployment_name(name) {
                    return Err(Error::unsupported_model(format!(
                        "invalid deployment name '{name}' for provider '{prov}': use {prov}/<deployment-name>, \
                         1-{MAX_DEPLOYMENT_NAME_LEN} characters from A-Z a-z 0-9 . _ -"
                    )));
                }
                name.to_string()
            }
            Some(m) => {
                let Some(mi) = info.models.iter().find(|mi| mi.model == m) else {
                    return Err(Error::unsupported_model(format!(
                        "unknown model '{m}' for provider '{prov}'. Known: {}",
                        info.models.iter().map(|mi| mi.model).collect::<Vec<_>>().join(", ")
                    )));
                };
                if let Some(mode) = mode {
                    if !mi.supports(mode) {
                        return Err(Error::unsupported_model(format!(
                            "model '{prov}/{m}' does not support mode '{mode}' (supports: {}). Models for '{mode}' from {prov}: {}",
                            mi.modes.iter().map(Mode::as_str).collect::<Vec<_>>().join(", "),
                            info.models.iter().filter(|x| x.supports(mode)).map(|x| x.model).collect::<Vec<_>>().join(", ")
                        )));
                    }
                }
                m
            }
            None => {
                let candidates = info.models.iter().filter(|m| mode.map(|md| m.supports(md)).unwrap_or(true));
                let mut candidates: Vec<&ModelInfo> = candidates.collect();
                if candidates.is_empty() {
                    return Err(Error::unsupported_model(format!(
                        "provider '{prov}' has no model for mode '{}'",
                        mode.map(|m| m.as_str()).unwrap_or("any")
                    )));
                }
                candidates.sort_by_key(|m| !m.default);
                candidates[0].model.to_string()
            }
        };
        Ok(Self { provider: prov, model })
    }

    pub fn qualified(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

pub fn provider_info(name: &str) -> Option<&'static ProviderInfo> {
    PROVIDERS.iter().find(|p| p.name == name)
}

/// All fully-qualified model names.
pub fn list_models() -> Vec<String> {
    PROVIDERS.iter().flat_map(|p| p.models.iter().map(|m| m.qualified())).collect()
}

/// Fully-qualified model names that support `mode`.
pub fn list_models_for(mode: Mode) -> Vec<String> {
    PROVIDERS.iter().flat_map(|p| p.models.iter().filter(|m| m.supports(mode)).map(|m| m.qualified())).collect()
}

/// Look up a model's registry entry.
pub fn model_info(provider: &str, model: &str) -> Option<&'static ModelInfo> {
    provider_info(provider)?.models.iter().find(|m| m.model == model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_aliases() {
        assert_eq!(ModelRef::parse("reducto").unwrap().qualified(), "reducto/standard");
        assert_eq!(ModelRef::parse("Reducto/Agentic").unwrap().qualified(), "reducto/agentic");
        assert_eq!(ModelRef::parse("reducto/R-1").unwrap().qualified(), "reducto/r-1");
        assert_eq!(ModelRef::parse("llama").unwrap().qualified(), "llamaparse/cost_effective");
        assert_eq!(ModelRef::parse("llama_parse/fast").unwrap().qualified(), "llamaparse/fast");
        assert!(ModelRef::parse("extend/bogus").is_err());
        assert!(ModelRef::parse("nope").is_err());
        assert!(ModelRef::parse("").is_err());
    }

    #[test]
    fn mode_aware_resolution() {
        assert_eq!(ModelRef::parse_for("reducto", Mode::Ocr).unwrap().qualified(), "reducto/standard");
        let e = ModelRef::parse_for("reducto/standard", Mode::Extract).unwrap_err();
        assert!(e.to_string().contains("does not support mode 'extract'"), "{e}");
        assert!(ModelRef::parse_for("datalab", Mode::Extract).is_err());
        assert_eq!(ModelRef::parse_for("extend", Mode::Extract).unwrap().qualified(), "extend/extraction_performance");
        assert_eq!(ModelRef::parse_for("reducto", Mode::Extract).unwrap().qualified(), "reducto/extract");
        assert!(list_models_for(Mode::Parse).len() < list_models().len());
        assert!(!list_models_for(Mode::Parse).contains(&"azure/read".to_string()));
        assert_eq!(ModelRef::parse_for("azure", Mode::Ocr).unwrap().qualified(), "azure/read");
        assert_eq!(ModelRef::parse_for("azure", Mode::Parse).unwrap().qualified(), "azure/layout");
        assert_eq!(ModelRef::parse_for("azure", Mode::Extract).unwrap().qualified(), "azure/invoice");
        assert!(list_models_for(Mode::Extract).iter().all(|m| {
            let (provider, model) = m.split_once('/').unwrap();
            model_info(provider, model).unwrap().supports(Mode::Extract)
        }));
        assert!(list_models_for(Mode::Extract).contains(&"mistral/ocr-latest".to_string()));
    }

    #[test]
    fn lists_models() {
        let m = list_models();
        assert!(m.contains(&"extend/parse_performance".to_string()));
        // Model ids may themselves contain '/': only the first one separates the provider.
        assert!(m.contains(&"opendocrouter/google/gemini-3-flash".to_string()));
        assert_eq!(
            model_info("opendocrouter", "google/gemini-3-flash").unwrap().qualified(),
            "opendocrouter/google/gemini-3-flash"
        );
        assert_eq!(m.len(), 99);
        assert!(m.contains(&"azure_openai/<deployment>".to_string()));
        assert!(!m.contains(&"mistral/ocr-4-0".to_string()), "retired 2026-09-30");
    }

    #[test]
    fn current_defaults() {
        assert_eq!(ModelRef::parse("openai").unwrap().qualified(), "openai/gpt-6-luna");
        assert_eq!(ModelRef::parse("claude").unwrap().qualified(), "anthropic/claude-sonnet-5-5");
        assert_eq!(ModelRef::parse("gemini").unwrap().qualified(), "gemini/4-hydrogen");
        // Deprecated Gemini ids stay registered so existing code keeps working.
        for m in ["gemini/2.5-flash", "gemini/2.5-pro", "gemini/3.5-flash"] {
            assert!(ModelRef::parse_for(m, Mode::Extract).is_ok(), "{m}");
        }
        assert_eq!(ModelRef::parse_for("llamaparse", Mode::Extract).unwrap().qualified(), "llamaparse/cost_effective");
    }

    #[test]
    fn deployment_names_keep_their_case() {
        let r = ModelRef::parse("azure_openai/My-GPT5.6_luna").unwrap();
        assert_eq!((r.provider.as_str(), r.model.as_str()), ("azure_openai", "My-GPT5.6_luna"));
        assert_eq!(r.qualified(), "azure_openai/My-GPT5.6_luna");
        // The provider part is still case-insensitive, and aliases work.
        assert_eq!(ModelRef::parse("Azure_OpenAI/Prod").unwrap().qualified(), "azure_openai/Prod");
        assert_eq!(ModelRef::parse("aoai/Prod").unwrap().qualified(), "azure_openai/Prod");
        assert_eq!(ModelRef::parse(" aoai / prod ").unwrap().qualified(), "azure_openai/prod");
        // Every mode is served by every deployment.
        for mode in Mode::ALL {
            assert_eq!(ModelRef::parse_for("aoai/Prod", *mode).unwrap().model, "Prod");
        }
        // A bare provider resolves to the placeholder (listings filter by it); the provider then
        // asks for a real deployment name.
        assert_eq!(ModelRef::parse("azure_openai").unwrap().qualified(), "azure_openai/<deployment>");
        // Other providers still lowercase and still reject unknown models.
        assert_eq!(ModelRef::parse("OpenAI/GPT-5.6-Luna").unwrap().qualified(), "openai/gpt-5.6-luna");
        assert!(ModelRef::parse("openai/My-Deployment").is_err());
    }

    #[test]
    fn deployment_names_are_validated() {
        for ok in ["a", "gpt-5.6-luna", "Prod_01", &"x".repeat(MAX_DEPLOYMENT_NAME_LEN)] {
            assert!(valid_deployment_name(ok), "{ok}");
            assert!(ModelRef::parse(&format!("azure_openai/{ok}")).is_ok(), "{ok}");
        }
        for bad in
            ["", "has space", "slash/inside", "ümlaut", "q?x=1", "#frag", &"x".repeat(MAX_DEPLOYMENT_NAME_LEN + 1)]
        {
            assert!(!valid_deployment_name(bad), "{bad:?}");
            let e = ModelRef::parse(&format!("azure_openai/{bad}")).unwrap_err();
            assert!(e.to_string().contains("deployment name"), "{e}");
        }
    }

    #[test]
    fn self_hosted_providers_need_no_key() {
        for name in SELF_HOSTED {
            let p = provider_info(name).unwrap_or_else(|| panic!("{name} is registered"));
            assert!(p.self_hosted() && !p.key_required(), "{name}");
        }
        assert!(!provider_info("reducto").unwrap().self_hosted());
        assert!(provider_info("reducto").unwrap().key_required());
        assert_eq!(ModelRef::parse_for("tesseract", Mode::Ocr).unwrap().qualified(), "tesseract/default");
        assert_eq!(ModelRef::parse_for("paddle", Mode::Parse).unwrap().qualified(), "paddleocr/default");
        assert_eq!(ModelRef::parse_for("paddleocr/vl", Mode::Ocr).unwrap().qualified(), "paddleocr/vl");
        assert_eq!(ModelRef::parse_for("vllm", Mode::Parse).unwrap().qualified(), "vllm/infinity-parser2-flash");
        assert_eq!(ModelRef::parse("vllm/Dots.MOCR").unwrap().qualified(), "vllm/dots.mocr");
        let v = serde_json::to_value(provider_info("docling").unwrap()).unwrap();
        assert_eq!(v["self_hosted"], true);
        assert_eq!(v["models"][0]["model"], "default");
        assert_eq!(serde_json::to_value(provider_info("reducto").unwrap()).unwrap()["self_hosted"], false);
    }
}
