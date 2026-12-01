# Test fixtures: where each payload comes from

Every provider parse path is tested against a payload in this directory. They come from three
places, matching the **Status** column in [`docs/providers/README.md`](../../../../docs/providers/README.md):

| Fixtures | Provider status | Origin |
|---|---|---|
| `reducto_*.json`, `extend_*.json`, `llamaparse_*.json` | live-verified | Trimmed responses captured from our own calls to the live APIs, on documents we made (`benchmark/datasets/synthetic-v1`, the "Hello LiteOCR" / "Cedar Ridge Supply" sample invoices). Run, job, file and project ids are replaced by obviously fake values of the same shape (`exr_FAKEextractRun0000001`, `pr_FAKE…`, `file_FAKE…`, `ext-fake…`, `pjb-fake…`, `00000000-0000-4000-8000-0000000000a1`): same prefix and length, so the parsers exercise the same paths. Signed URLs keep their structure with `REDACTED` / `example-storage.invalid` in place of the account, host and signature, and dashboard links point at the fake id. The provider pages say which file is which. |
| `azure_openai_responses_parse_live.json` | live-verified | A response captured from a live Azure OpenAI deployment (GlobalStandard `gpt-5.6-luna`) parsing `synthetic-v1/docs/multipage_001.pdf`; response, message and reasoning ids zeroed, user-level fields emptied. `azure_openai_responses_parse.json` stays hand-built to the documented schema. |
| `openai_responses_parse_live.json`, `anthropic_parse_live.json`, `gemini_parse_live.json` | live-verified | Responses captured on 2026-12-01 from the live APIs (`gpt-6-luna`, `claude-sonnet-5-5`, `gemini-4-hydrogen`) parsing `synthetic-v1/docs/multipage_001.pdf`; response, message and tool ids zeroed, opaque reasoning payloads removed. The providers' other fixtures stay hand-built to the documented schema. |
| `docling_*.json`, `tesseract_headings.tsv` | verified locally | Real output of a locally installed docling-serve / Tesseract on `synthetic-v1` documents. |
| `anthropic_*`, `azure_*` (incl. `azure_openai_responses_parse.json`), `datalab_*`, `gemini_*`, `google_documentai_*`, `landingai_*`, `mathpix_*`, `mistral_*`, `openai_*`, `opendocrouter_*`, `paddleocr_*`, `textract_*`, `unstructured_*`, `upstage_*`, `vllm_*` | docs-only | Hand-built to the response *schema* each provider documents, filled with our own sample content. They are not copies of the providers' documentation examples. |
| `rules_text_sparse_note.json` | n/a | A verbatim copy of `benchmark/datasets/parsebench/rules/text_sparse_note.json`, derived from [ParseBench](https://huggingface.co/datasets/llamaindex/ParseBench) (LlamaIndex, Apache-2.0); see that dataset's README for attribution. |

When you replace a hand-built fixture with a real response, redact every credential, signed URL,
run / job / file / account / project id, dashboard or studio link and any personal data before
committing (replace ids with fake ones of the same format, as above), update the matching sample in
`docs/providers/<name>.md`, and update this table.
