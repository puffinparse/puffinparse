//! Provider implementations.

pub mod extend;
pub mod llamaparse;
pub mod reducto;
// Providers below are being implemented in parallel; each file is owned by one contributor.
pub mod anthropic;
pub mod azure;
pub mod azure_openai;
pub mod datalab;
pub mod gemini;
pub mod google_documentai;
pub mod landingai;
pub mod mathpix;
pub mod mistral;
pub mod openai;
// Hosted router over many parsing models (vendor-qualified model ids).
pub mod opendocrouter;
pub mod textract;
pub mod unstructured;
pub mod upstage;
// Shared helpers for the vision-LLM providers (gemini, openai, azure_openai, anthropic).
pub(crate) mod vlm;
// Self-hosted / local engines (no API key).
pub mod docling;
pub(crate) mod local;
pub mod paddleocr;
pub mod tesseract;
pub mod vllm;

use crate::error::{Error, Result};
use crate::provider::Provider;
use std::sync::Arc;

/// Instantiate a provider by name.
pub fn build(name: &str) -> Result<Arc<dyn Provider>> {
    match name {
        "reducto" => Ok(Arc::new(reducto::Reducto)),
        "extend" => Ok(Arc::new(extend::Extend)),
        "llamaparse" => Ok(Arc::new(llamaparse::LlamaParse)),
        "mistral" => Ok(Arc::new(mistral::Mistral)),
        "azure" => Ok(Arc::new(azure::Azure)),
        "textract" => Ok(Arc::new(textract::Textract)),
        "gemini" => Ok(Arc::new(gemini::Gemini)),
        "openai" => Ok(Arc::new(openai::OpenAi)),
        "azure_openai" => Ok(Arc::new(azure_openai::AzureOpenAi)),
        "anthropic" => Ok(Arc::new(anthropic::Anthropic)),
        "mathpix" => Ok(Arc::new(mathpix::Mathpix)),
        "datalab" => Ok(Arc::new(datalab::Datalab)),
        "unstructured" => Ok(Arc::new(unstructured::Unstructured)),
        "upstage" => Ok(Arc::new(upstage::Upstage)),
        "landingai" => Ok(Arc::new(landingai::LandingAi)),
        "google_documentai" => Ok(Arc::new(google_documentai::GoogleDocumentAi)),
        "opendocrouter" => Ok(Arc::new(opendocrouter::OpenDocRouter)),
        "tesseract" => Ok(Arc::new(tesseract::Tesseract)),
        "docling" => Ok(Arc::new(docling::Docling)),
        "paddleocr" => Ok(Arc::new(paddleocr::PaddleOcr)),
        "vllm" => Ok(Arc::new(vllm::Vllm)),
        other => Err(Error::unsupported_model(format!("unknown provider '{other}'"))),
    }
}
