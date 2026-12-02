# Azure OpenAI (Responses API)

> **Status: live-verified.** The `#[ignore]`d live test passes against a real Azure OpenAI
> resource (a GlobalStandard `gpt-5.6-luna` deployment in East US): a two-page PDF parsed through
> `input_file`, and a structured extraction from an image, both priced from real token usage with
> `AZURE_OPENAI_MODEL`. The fixture under `crates/puffinparse-core/tests/fixtures/` follows
> Microsoft's documented response shape rather than a captured live response. Other deployment
> types and regions may differ, particularly in PDF support.

## 1. Summary

| | |
|---|---|
| Provider name | `azure_openai` (alias `aoai`) |
| Model string | `azure_openai/<deployment-name>`: **your Azure deployment name**, not an OpenAI model id |
| Endpoint | `AZURE_OPENAI_ENDPOINT`, e.g. `https://<resource>.openai.azure.com` or `https://<resource>.cognitiveservices.azure.com` (override: `base_url` on the request). No default. A trailing `/`, `/openai` or `/openai/v1` is tolerated. |
| API key | `AZURE_OPENAI_API_KEY` (or `api_key` on the request), sent as the `api-key` header |
| Base model (optional) | `provider_options.base_model`, `AZURE_OPENAI_MODEL` (one model, or `deployment=model,...` per deployment), or a deployment named after its model: the OpenAI model the deployment runs, e.g. `gpt-5.6-luna`. Used for pricing and sampling only. |
| Docs | <https://learn.microsoft.com/azure/ai-foundry/openai/how-to/responses> |
| Endpoint called | `POST {endpoint}/openai/v1/responses`: the v1 Responses API, no `api-version` parameter. One synchronous call per document, no polling. |
| Modes | `parse`, `ocr` (derived from `parse`), `extract` |
| Checked against | 2026-12-01, live: a GlobalStandard `gpt-5.6-luna` deployment in East US (PDF parse and image extraction); the `#[ignore]` live test passes. `tests/fixtures/azure_openai_responses_parse.json` follows the documented shape; `azure_openai_responses_parse_live.json` is a redacted live response |
| Implementation | `crates/puffinparse-core/src/providers/azure_openai.rs` (the request and response handling is shared with `openai.rs`) |

This is the [OpenAI provider](openai.md) pointed at an Azure OpenAI resource: same Responses API
body, same prompt, same strict JSON schema, same response mapping. The differences are the URL, the
`api-key` header, and that the model is a deployment name you chose. Like the OpenAI provider it is
a general vision LLM asked to transcribe a document page by page, so **there are no bounding boxes,
no per-block types and no confidences**.

Not to be confused with [`azure`](azure.md), which is Azure AI Document Intelligence (a layout and
OCR service with its own models).

## 2. Models exposed by PuffinParse

| Model | Provider parameters PuffinParse sets | Estimated price (`pricing.json`) |
|---|---|---|
| `azure_openai/<deployment-name>` | `model=<deployment-name>` (case kept); `reasoning.effort=low` or `temperature=0` only when the base model is known | none of its own; see below |

**The model part is your deployment name.** Azure routes a call by deployment, and you name
deployments yourself, so PuffinParse accepts any name of 1 to 64 characters from `A-Z a-z 0-9 . _ -`
and keeps its case (`azure_openai/Prod-Luna` sends `"model": "Prod-Luna"`). The provider part is
case-insensitive as usual. `puffinparse models` lists the provider once, as
`azure_openai/<deployment>`; a bare `azure_openai`, or that placeholder itself, is rejected with an
`input` error asking for the real name before any request is made.

**Pricing.** A deployment name does not say which model it runs, so PuffinParse needs to be told,
or to be able to read it off the name. The base model is the first of:

1. `provider_options={"base_model": "gpt-5.6-luna"}`, for one call. It affects the call's cost,
   not the up-front estimate. It is consumed by PuffinParse and never sent to Azure.
2. The deployment's own entry in `AZURE_OPENAI_MODEL`, which takes comma-separated
   `deployment=model` pairs: `AZURE_OPENAI_MODEL=Sol-Prod=gpt-6.1-sol,Terra-Eu=gpt-6.1-terra`.
   Deployment names keep their case, as in the model string.
3. The deployment name itself, lowercased, when it is an OpenAI model id in the table below: a
   deployment named `gpt-6.1-sol` (or `GPT-6.1-Sol`) is priced as `gpt-6.1-sol`, even when a bare
   default (4) is set.
4. The bare model in `AZURE_OPENAI_MODEL`: `AZURE_OPENAI_MODEL=gpt-5.6-luna` prices every other
   deployment as that model, and a bare entry in a map (`Sol-Prod=gpt-6.1-sol,gpt-6-luna`) does
   the same. At most one bare entry.

The environment variable (2 and 4) and the name (3) price both the per-page estimate
(`estimate_cost`, `eval run` budgets) and the exact call cost, so an `eval run` comparing three
deployments prices each at its own model. A malformed `AZURE_OPENAI_MODEL` (two bare entries, an
empty model, an invalid deployment name, a deployment listed twice) is an `input` error on every
`azure_openai` call and when `eval run` plans, never a silent fallback.
* The name must be in the OpenAI provider's per-token table (`PRICES` in `openai.rs`: gpt-6,
  gpt-5.x, gpt-4.1 and gpt-4o series); an `openai/` prefix is accepted. The estimate is the same
  ~1,500 input + ~700 output tokens per page as `openai/*`; the call cost uses the real
  `usage.input_tokens` / `usage.output_tokens`.
* **Unset or unknown, the cost is unknown**: `cost_usd` is `None`, `estimate_cost` returns `None`,
  and `eval` lists the model under `unpriced_models`. `eval run` refuses an unpriced model, because
  a spending cap cannot bound what it cannot price.
* These are **OpenAI's** list prices. Azure bills its own rates, which can differ by deployment
  type (Global, Data Zone, Regional) and region; check the
  [Azure OpenAI pricing page](https://azure.microsoft.com/pricing/details/cognitive-services/openai-service/)
  and use `set_pricing({"azure_openai/<deployment-name>": …})` for your own per-page rate. Such an
  entry wins over the base model for estimates, and prices calls that have no base model; a call
  with a known base model is still costed from its token usage.

`metadata.azure_openai_input_tokens` / `azure_openai_output_tokens` carry the raw token counts.

## 3. Request flow PuffinParse uses

One call. `POST {endpoint}/openai/v1/responses`, header `api-key: <key>` (no `Authorization`
header), JSON body:

```jsonc
{
  "model": "Prod-Luna",                       // your deployment name
  "input": [{
    "role": "user",
    "content": [
      {"type": "input_file", "filename": "report.pdf", "file_data": "data:application/pdf;base64,JVBER…"},
      // …or, for images: {"type": "input_image", "image_url": "data:image/png;base64,iVBOR…", "detail": "high"}
      {"type": "input_text", "text": "Transcribe this document. …"}
    ]
  }],
  "text": {"format": {"type": "json_schema", "name": "puffinparse_pages", "schema": { … }, "strict": true}},
  "max_output_tokens": 32000,
  "reasoning": {"effort": "low"},             // only with a known reasoning base model
  "store": false
}
```

* **Input handling** is exactly the OpenAI provider's: path and bytes are read locally, a URL is
  downloaded by PuffinParse and inlined as a `data:` URL; PDFs go as `input_file`, images as
  `input_image`, anything else is an `input` error before any network call.
* **PDF input needs a deployment that accepts file input.** Azure added PDF `input_file` support to
  the Responses API for vision-capable models, but availability depends on the model, the
  deployment type and the region. It works on a GlobalStandard `gpt-5.6-luna` deployment (verified
  live); other deployments may differ, and if yours rejects `input_file`, convert pages to images
  (`input_image` is the long-standing path).
* **Sampling depends on the base model.** With a known gpt-4.x base model PuffinParse sends
  `temperature: 0`; with a reasoning model (gpt-5.x, gpt-6) it sends `reasoning: {"effort": "low"}`.
  **Without a base model it sends neither**, because each family rejects the other's field; the
  deployment then runs at its default sampling and reasoning effort. Set either one yourself through
  `provider_options` if you need it.
* **`provider_options` is merged into the body verbatim** (deep merge), except `strict` and
  `base_model`, which PuffinParse consumes. `provider_options={"model": "Other-Deployment"}` replaces
  the deployment name in the body.
* `pages`, `language`, `output="text"` and `store: false` behave as for [OpenAI](openai.md#3-request-flow-puffinparse-uses).

## 4. Response mapping

Identical to the [OpenAI provider](openai.md#4-response-mapping): `output[].content[]` parts of type
`output_text` are concatenated and parsed as the structured answer; each page becomes one `text`
block with no geometry; `id` becomes `provider_job_id`; `usage` drives `provider_cost_usd` (when the
base model is known); `status: "incomplete"` / `"failed"` and `refusal` parts become `provider`
errors attributed to `azure_openai`. `ExtractResponse.fields` is always empty and `citations=True`
is recorded as `metadata.azure_openai_citations_unsupported = true`.

Azure's response carries a few extra keys (`content_filters`, `user`, …) that PuffinParse ignores;
they are visible with `include_raw=True`. Trimmed response
(`crates/puffinparse-core/tests/fixtures/azure_openai_responses_parse.json`, built from the
documented shape):

```json
{
  "id": "resp_00000000000000000000000000000000",
  "object": "response",
  "status": "completed",
  "model": "gpt-5.6-luna",
  "output": [
    { "id": "rs_…", "type": "reasoning", "summary": [] },
    { "id": "msg_…", "type": "message", "status": "completed", "role": "assistant",
      "content": [{ "type": "output_text", "annotations": [],
                    "text": "{\"pages\":[{\"page_number\":1,\"markdown\":\"# Quarterly Report…\"}]}" }] }
  ],
  "usage": { "input_tokens": 2840, "output_tokens": 366, "total_tokens": 3206 },
  "store": false
}
```

## 5. Errors, status codes, rate limits, timeouts

Azure uses the OpenAI error envelope, `{"error": {"code", "message", …}}`; `Error::from_http` keeps
the nested `error.message`:

| Status | Trigger | PuffinParse `ErrorKind` |
|---|---|---|
| 400 | invalid schema, unsupported parameter, unsupported input type for the deployment, content filter (`code: "content_filter"`) | `bad_request` |
| 401 | missing or wrong `api-key` | `authentication` |
| 403 | key or network rules do not allow the resource | `authentication` |
| 404 | `DeploymentNotFound`: no deployment with that name on the resource (check the case) | `bad_request` |
| 429 | the deployment's tokens-per-minute or requests-per-minute quota | `rate_limit` (retried) |
| 5xx | service errors | `provider` (retried) |

A missing endpoint is an `authentication` error naming `AZURE_OPENAI_ENDPOINT`; a missing key one
naming `AZURE_OPENAI_API_KEY`. Retries, deadlines and `max_output_tokens` behave as for
[OpenAI](openai.md#5-errors-status-codes-rate-limits-timeouts). Quotas are per deployment and set
when you create it.

## 6. Gotchas

* **The model is the deployment name, case kept.** `azure_openai/prod-luna` and
  `azure_openai/Prod-Luna` are different deployments to Azure. Every other provider's model ids are
  lowercased; this one is not.
* **Pricing needs a base model** (§2). Without `AZURE_OPENAI_MODEL`, `base_model`, a deployment
  named after its model or a `set_pricing` entry the cost is `None`, and `eval run` refuses the
  deployment. A bare `AZURE_OPENAI_MODEL` applies only to deployments with neither a
  `deployment=model` entry nor a name that is a known model; a deployment named after a model it
  does not run needs its own `deployment=model` entry, which overrides the name. Only the
  environment variable and the name price the up-front estimate: `base_model` prices the call.
* **Without a known base model no sampling field is sent** (§3), so a reasoning deployment runs at
  its default effort, which can cost more output tokens than the OpenAI provider's `low`. A base model
  PuffinParse does not know (a fine-tune, a typo) is treated the same way.
* **PDF input is per deployment** (§3): verified on a GlobalStandard deployment, not on every type and region.
* **Strict structured outputs**, **no geometry**, **prompt-level `pages`** and **hallucination as
  the failure mode** all apply exactly as in [OpenAI's gotchas](openai.md#6-gotchas).
* **Data handling** follows your Azure resource and its deployment type: prompts and completions
  are not used for training; abuse monitoring may store flagged content in the resource's geography
  unless Microsoft approves modified abuse monitoring. **Where documents are processed depends on
  the deployment type:** regional (Standard) deployments process within the resource's geography,
  Data Zone deployments anywhere in the data zone (e.g. the US), and **Global** deployments in any
  geography where the model is deployed. Data stored at rest stays in the resource's geography for
  all three. If documents must be processed in one geography, use a regional or Data Zone
  deployment. `puffinparse eval recommend` shows the summary with sources.

## 7. Useful `provider_options` passthrough

```python
# 1. Price the call: name the model the deployment runs (or set AZURE_OPENAI_MODEL once).
puffinparse.parse("report.pdf", model="azure_openai/Prod-Luna",
              provider_options={"base_model": "gpt-5.6-luna"})

# 2. A gpt-4.1 deployment: base_model makes PuffinParse send temperature 0.
puffinparse.parse("scan.png", model="azure_openai/gpt41-mini-eu",
              provider_options={"base_model": "gpt-4.1-mini"})

# 3. Reasoning effort without a base model.
puffinparse.parse("handwritten.pdf", model="aoai/Prod-Luna",
              provider_options={"reasoning": {"effort": "medium"}})

# 4. Extraction with a schema strict mode rejects.
puffinparse.extract("invoice.pdf", schema=schema_with_patterns,
                model="azure_openai/Prod-Luna", provider_options={"strict": False})
```

```bash
export AZURE_OPENAI_ENDPOINT=https://my-resource.openai.azure.com
export AZURE_OPENAI_API_KEY=...
export AZURE_OPENAI_MODEL=gpt-5.6-luna      # optional: pricing
puffinparse parse report.pdf -m azure_openai/Prod-Luna

# Several deployments, each priced as its own model (a bare entry covers the rest):
export AZURE_OPENAI_MODEL=Sol-Prod=gpt-6.1-sol,Terra-Eu=gpt-6.1-terra,gpt-6-luna
```

## 8. Links

* Responses API on Azure OpenAI: <https://learn.microsoft.com/azure/ai-foundry/openai/how-to/responses>
* v1 API lifecycle (no `api-version`): <https://learn.microsoft.com/azure/ai-foundry/openai/api-version-lifecycle>
* Deployment types: <https://learn.microsoft.com/azure/ai-foundry/openai/how-to/deployment-types>
* Data, privacy and security: <https://learn.microsoft.com/azure/ai-foundry/responsible-ai/openai/data-privacy>
* Abuse monitoring: <https://learn.microsoft.com/azure/ai-foundry/openai/concepts/abuse-monitoring>
* Pricing: <https://azure.microsoft.com/pricing/details/cognitive-services/openai-service/>
