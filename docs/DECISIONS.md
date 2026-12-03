# Decision log

Architecture decision records, newest last. One entry per decision that someone might
otherwise re-litigate. Format: context → decision → consequences. Add an entry when you
change direction; do not edit old entries, supersede them.

## ADR-1: Rust core with a thin Python wrapper

**Context.** The brief asks for "fastest and litest" and a Python SDK. Provider calls are
HTTP + JSON; the benchmark needs Levenshtein over long documents.

**Decision.** All provider logic, normalisation, routing, pricing and metrics live in the
`liteocr-core` crate. Python (`python/liteocr`) is a typed wrapper over a PyO3 module
(`liteocr._core`) and holds no provider logic. The CLI is a separate crate on the same core.

**Consequences.** One implementation to test per provider; a future gateway server and a
TypeScript SDK reuse the core. Cost: Python contributors need a Rust toolchain
(`maturin develop`), and wheels must be built per platform (handled by `release.yml`).

## ADR-2: `"<provider>/<model>"` model strings, LiteLLM style

**Decision.** The `model` string selects provider and quality tier (`reducto/r-1`,
`llamaparse/agentic`). A bare provider name selects its default. Provider-specific knobs go in
`provider_options` and are merged verbatim into the provider request.

**Consequences.** Switching provider is a one-string change; the response shape never depends
on options. The registry in `crates/liteocr-core/src/model.rs` is the only place models are
declared; pricing is keyed by the same string.

## ADR-3: Normalised, top-left-origin bounding boxes

**Decision.** Every block bbox is `{x0, y0, x1, y1}` in `0..=1` of the page. Reducto already
reports normalised boxes; Extend and LlamaParse boxes are divided by the page dimensions they
report. Boxes are `None` when dimensions are unknown.

**Consequences.** Consumers can draw overlays without knowing page size or DPI. Precision of
Extend's DPI-scaled coordinates is preserved because the division uses the same units.

## ADR-4: Extend always via `/parse_runs`; Reducto sync by default

**Decision.** Extend's sync `/parse` has a 5-minute hard limit and its docs call it
"for onboarding"; LiteOCR always creates a run and polls. Reducto's sync `/parse` allows 15
minutes and returns inline, so it is the default; `provider_options.async = true` switches to
`/parse_async` + `/job/{id}`.

**Consequences.** One code path per provider is exercised by default; both are covered by the
same unified deadline (`timeout`), so polling never exceeds the caller's budget.

## ADR-5: Page reconstruction rules

**Decision.** Pages are the unit of the unified response. Reducto is asked for `chunk_mode=page`
and pages are derived from `blocks[].bbox.page`; Extend uses page chunks and
`metadata.page.number`; LlamaParse's JSON result is already per page. Chunk-level markdown from
the provider is preferred over re-joining blocks, so the page markdown is what the provider
itself renders.

**Consequences.** Benchmarks compare provider-rendered markdown, not a LiteOCR re-rendering.

## ADR-6: Cost is computed from a list-price table, not from provider credits

**Decision.** `cost_usd = pages × per_page_usd` from `pricing.json`, overridable at runtime.
Provider credits are passed through in `usage.credits` but not converted: Reducto credits are
null on new pricing plans, Extend credits depend on the plan's $/credit, and LlamaParse reports 0
credits until billing settles.

**Consequences.** Costs are comparable across providers and stable, but are list prices; the
benchmark labels them as such.

## ADR-7: Benchmark ground truth is exact by construction; metrics are deterministic

**Decision.** `synthetic-v1` renders documents from the same source as the truth markdown, so
there is no annotation noise. Metrics are text-only (char similarity, CER, WER, word F1, order,
table) computed in Rust. No LLM judge is required for the leaderboard.

**Consequences.** Fully reproducible and cheap to run, but synthetic documents are cleaner than
real scans; the combined open dataset (ADR-10) is the answer to that, not a looser scorer.

## ADR-8: Benchmark runs disable provider result caches

**Context.** LlamaParse caches results for 48 hours; a re-run returned in ~450 ms instead of
~9 s and would have misreported latency.

**Decision.** `bench run` passes cache-busting options per provider (`do_not_cache` +
`invalidate_cache` for LlamaParse) unless `--allow-cache` is given.

**Consequences.** Latency in the leaderboard reflects real processing. Repeated runs cost real
credits.

## ADR-9: (withdrawn)

Repository housekeeping that no longer applies.

## ADR-10: Combined open benchmark instead of a new vendor benchmark

**Context.** Each vendor publishes a benchmark it wins (ParseBench, RealDocBench,
LongExtractBench).

**Decision.** LiteOCR will not author a competing "vendor-neutral" opinion benchmark. It will
run every public benchmark through one harness with one scoring pipeline and publish per-dataset
and combined scores, with every input, truth and output inspectable online. Datasets whose
license permits redistribution are vendored in the repo; others are downloaded by an adapter at
run time with the upstream revision pinned in the manifest.

**Consequences.** The site is the verification surface; the CLI is the reproduction surface.
Some benchmarks (olmOCR-bench) need their own scorer implemented rather than transcript
similarity.

## ADR-11: Modes — providers are only interchangeable within a mode

**Context.** "OCR provider" covers different products: plain text recognition (Textract
DetectDocumentText, Azure Read, Google Document OCR), layout-aware parsing to markdown and typed
blocks (Reducto, Extend, LlamaParse, Mistral OCR, Datalab, Unstructured, Upstage, Landing AI),
and schema-driven structured extraction (Reducto Extract, Extend Extract, LlamaExtract, Azure
prebuilt models, Textract Queries/Forms, vision LLMs with structured output). Swapping a parse
model for an extract model is not a like-for-like switch.

**Decision.** The core defines `Mode::{Parse, Ocr, Extract}` with its own request/response
type per mode (`DocumentRequest → ParseResponse`, `DocumentRequest → TextResponse`,
`ExtractRequest → ExtractResponse`) and its own entry point (`parse`, `ocr`, `extract`).
Every registry model declares the modes it supports; resolution (`ModelRef::parse_for`) and
the `Router` reject models outside the requested mode. Pricing is per model *and* mode.
A layout provider serves `ocr` by deriving lines/words from its parse output (marked with
`liteocr_derived_from = "parse"`), so plain-text callers can still use it, but native OCR
endpoints override that when they exist.

**Consequences.** The Python API becomes `liteocr.parse` / `liteocr.ocr` / `liteocr.extract`
(the pre-release `liteocr.ocr` that meant parse is renamed; nothing was published). Vision
LLMs (Gemini, OpenAI, Anthropic) fit as parse/extract models without geometry, which the
response makes explicit by returning blocks without boxes. Adding a fourth mode (classify,
split) is additive: a new enum variant, types, trait method and entry point.

## ADR-12: Provider fan-out rules

**Decision.** Each provider lives in one file (`crates/liteocr-core/src/providers/<name>.rs`),
is declared up front in `providers/mod.rs`, and is implemented independently against the
`Provider` trait. Shared registration points (`model.rs` registry, `pricing.json`,
`build()`, README table, `.env.example`) are edited only by the integrator after a provider
lands, from snippets in the provider's hand-off. Providers without a key in the environment are
implemented from official docs with fixtures built from documented responses and `#[ignore]`
live tests; the task board records which ones have been verified live.

**Consequences.** Many providers can be built in parallel without merge conflicts; the cost is a
short integration step per provider and, for unverified providers, a "docs-only" label until
someone with a key runs the live tests.

## ADR-13: Native-format compatibility is a renderer over the unified response

**Context.** The unified response is the product, but it is also the migration cost: a team already
parsing Reducto's `result.chunks[].blocks[].bbox.left` cannot try another provider without
rewriting the code that reads the result. The one thing that would make switching free is getting
answers back in the shape they already parse.

**Decision.** Add `crates/liteocr-core/src/compat/`: a pure, infallible renderer
`render_parse(&ParseResponse, Format) -> serde_json::Value` (plus a best-effort `render_extract`)
with one module per vendor shape — `Format::{Liteocr, Reducto, Extend, LlamaParse}`. It is applied
*after* a call, not inside it: `parse`/`ocr`/`extract` keep returning the unified structs,
`DocumentRequest.output_format` only records and validates the caller's choice
(`validate_output_format`), and the SDK/CLI call `ParseResponse::to_format(&str)` on the result.
So routing, retries, pricing, fallbacks and every existing test are untouched.

What is promised is **structural fidelity, not semantic identity**: the vendor's key set, nesting,
chunk/page and block counts, content strings, block-type vocabulary and coordinate units. Fields
LiteOCR does not model are rendered `null`/empty and enumerated in `docs/COMPAT.md`, never invented.
Extend and LlamaParse need a page size for their unit boxes; when the source provider reports none
(Reducto, vision LLMs) the renderer assumes a 1000×1000 page and, for Extend, records
`metadata.liteocr_synthetic_page_dims = true` in the run's free-form metadata map.

The claim is enforced rather than asserted: for each provider, `compat/roundtrip.rs` runs
`fixture → provider::normalize → render_parse(same format)` and compares against the original
fixture with a `skeleton_diff` (key sets, counts, contents, types up to the provider's own forward
mapping, boxes within 1e-6, billed pages), plus cross-format and no-geometry cases. The tests live
in the crate because the `normalize` functions are `pub(crate)`.

**Consequences.** Adding a fourth shape is one module plus one enum variant. Lossy edges are real
and documented: type mappings are not injective (Extend's `key_value` returns as `text`), the
Reducto render uses a reduced vocabulary (`footnote`/`caption`/`formula`/`other` → `Text`), and
`render_extract` is explicitly weaker than the parse path until extract fixtures exist for all
three providers. Because the renderer only reads the unified types, any provider added later gets
all three native shapes for free — and any unified field a new provider cannot fill shows up as a
`null` in someone's vendor-shaped payload, which is the honest outcome.

## ADR-14: The Node.js SDK is a napi-rs addon over the same core

**Context.** A TypeScript SDK was on the roadmap once the Python surface stabilised. The options
were a WASM build, a wrapper around the CLI, or a native N-API addon.

**Decision.** `crates/liteocr-node` exposes the core through napi 3; the `js/` package is a thin
layer. The addon only converts values: requests and responses cross as the core's serde JSON,
errors as a prefixed JSON payload (`LITEOCR_CORE_ERROR:<json>`) that the JS layer rebuilds into
typed `LiteOCRError` subclasses. The JS layer converts to camelCase with explicit per-type
converters; `data`, `metadata` and `raw` are never renamed, and `index.d.ts` is hand-written
against SPEC §5 (the napi-generated `native.d.ts` is internal). The crate is a normal workspace
member: napi's `dyn-symbols` keeps `cargo test --workspace` free of Node. It uses
`deny(unsafe_code)` because napi's macro expansion is incompatible with `forbid`, and declares
`rust-version = "1.88"` (napi 3) while the rest of the workspace stays at 1.80. `timeout` is in
seconds, as in the other SDKs, and `LiteOCRError.kind` uses the ErrorKind serde values.

**Consequences.** One implementation behind three surfaces (Python, Node, CLI). No provider logic
in JS. Prebuilt binaries per platform are required for `npm install` without a Rust toolchain;
the release matrix builds them but publishing is not wired yet.

## ADR-15: The gateway is a thin axum layer over the core, TOML-configured, with no database

**Context.** LiteLLM's proxy is what teams actually deploy: one endpoint, central keys, budgets and
logs. LiteOCR needed the same without growing a second implementation of providers.

**Decision.** `crates/liteocr-server` (axum + tower-http, which are HTTP frameworks, not provider
SDKs) calls `liteocr_core::{parse, ocr, extract}` and runs its own fallback loop, because the core
`Router` cannot give each target its own credentials or base URL. Configuration is TOML (already
idiomatic in Rust, lighter than YAML). Usage and budget state live in memory with an optional
JSON state file; a database is out of scope. Clients may not send `api_key` or `base_url`, so they
cannot redirect the gateway's credentials, and local file paths are refused. Provider credential
failures map to 502, not 401, because the caller's own key was valid.

**Consequences.** Single binary, no infrastructure to run. Budgets can be overshot by requests in
flight, and key changes need a restart. A database, HTTP key management, async job endpoints and
metrics auth are follow-ups, not blockers.

## ADR-16: Vendor only what the licence permits; index the rest

**Context.** The combined benchmark (ADR-10) pulls in public datasets whose licences differ:
olmOCR-bench is ODC-BY-1.0, OmniDocBench has no licence and is marked research-only /
non-commercial.

**Decision.** A dataset is vendored into the repo (with attribution) only when its licence permits
redistribution. Otherwise the repo holds a manifest with upstream paths, a pinned revision and
image/truth hashes, and the adapter materialises the data locally. Combined datasets are
versioned and never rewritten once results exist (`combined-v2` supersedes `combined-v1` for new
runs). Upstream tests that cannot be expressed faithfully in the shared rule schema are skipped
and counted, never weakened silently; the one relaxed mapping (olmOCR "left/right of" → same row)
is counted as relaxed.

**Consequences.** Anyone can reproduce every score, but index-only sources need a fetch step before
a run (their documents carry a `fetch-required` tag). Stats files make the coverage of each
conversion auditable.

## ADR-17: The benchmark results viewer stays vanilla JS

**Context.** The pre-release task list had an open choice for `benchmark/site/` between a React app on a third-party
component kit (PDF viewer and layout overlays out of the box) and the zero-build vanilla viewer. The viewer has
to be where every benchmark claim can be checked: page rendering, side-by-side outputs, diffs,
rule checklists, bbox overlays, charts, deep links.

**Decision.** Keep static HTML/CSS/ES2018 in `benchmark/site/src/`: no framework, no bundler, no
npm install; the build stays stdlib Python (Pillow optional). The one third-party runtime
dependency is pdf.js, loaded lazily from cdnjs at a pinned version with SRI, only when a PDF is
opened, with the build-time PNG as fallback. Overlays and charts are inline SVG. The per-document
rule checklist uses a JS port of `liteocr-core`'s `score_rules`, and every rules page compares its
count with the recorded Rust score and flags any disagreement.

**Consequences.** Vercel and Pages build the site with one `uv run` command and nothing to audit.
The data contract (`data/index.json`, `data/runs/`, `data/outputs/…/<doc>.{md,json}`) is
independent of the front-end, so this can be revisited without touching the build. The JS port
must follow scorer changes in `bench.rs`; the mismatch badge makes drift visible.

## ADR-18: Webhooks are exposed as primitives, not received

**Context.** The pre-release task list asked for "webhooks instead of polling". An SDK cannot host an HTTP endpoint,
and providers differ: Reducto and LlamaParse accept a per-job webhook URL, Extend only has
workspace-level webhook endpoints.

**Decision.** LiteOCR offers `submit_parse` / `retrieve_parse` plus a pure `parse_webhook` /
`resolve_webhook` that normalises a provider's webhook body into `JobStatus` (doing one retrieve
when the body only names the job). `JobHandle` is serialisable and secret-free; credentials are
resolved again at retrieve time. `DocumentRequest.webhook_url` maps to per-job provider webhooks
where they exist and is rejected with an input error where they don't. Only `parse` mode has jobs
for now.

**Consequences.** Users wire LiteOCR into their own web handler; the gateway (ADR-15) can later add
job endpoints on top of the same primitives. Webhook body shapes come from vendor docs until real
deliveries are captured.

## ADR-19: Local and self-hosted engines are out-of-process providers

**Context.** SPEC §1 listed local models as a v0.1 non-goal, but LiteOCR was unusable without a
paid key and the benchmark had no open baseline.

**Decision.** Support local and self-hosted engines only as providers that call out of process: a
CLI binary via `tokio::process` (Tesseract, with `pdftoppm` for PDFs) or an HTTP server the user
runs (docling-serve, PaddleOCR/PaddleX serving). No C bindings, FFI, embedded runtimes or model
weights ship in LiteOCR. They are listed in `model::SELF_HOSTED`, need no key, and are priced at
0.0 with source "self-hosted".

**Consequences.** `#![forbid(unsafe_code)]` and the no-SDK rule still hold. Benchmark latency for
these engines depends on the user's hardware, so leaderboard rows need a hardware note. Live tests
need a binary or a server rather than a key.

## ADR-20: The scorer is versioned; committed runs are re-scored offline

**Context.** The first combined run exposed scorer defects (HTML tables scored 0, tokenised
punctuation in rule text, a dead `bag_of_sentences` threshold) that moved the leaderboard by up to
four points. Re-calling providers to fix a scoring bug would cost money and change latency and
provider versions at the same time.

**Decision.** Any scorer change that moves scores bumps `SCORER_VERSION` in `liteocr-core` and
re-scores committed runs from their saved outputs with `liteocr bench rescore`, never by
re-calling providers; measured latency and cost are kept. Result JSON records `scorer_version`
(absent = 1) and `rescored_at`. The viewer's JS rule checker follows every scorer version and
flags any document where it disagrees with the recorded Rust score. The `bag_of_sentences`
threshold of 0.8 is justified by sentences the reference extraction fused together. The table
structure metric is TEDS on the row/cell grid and is named `teds_grid`, not TEDS, because the
truth has no header/body or span structure.

**Consequences.** Leaderboards stay comparable across scorer fixes at no cost, and a reader can see
which scorer produced a number. Saved outputs are part of every committed run (already required).

## ADR-21: Gateway jobs are owned, not routed

**Context.** ADR-18 left gateway job endpoints for later; ADR-15 gave the gateway fallbacks and
per-key budgets.

**Decision.** `/v1/jobs` submits to exactly one deployment (an alias's first target, or the next in
a round-robin rotation) with no fallback: failures only surface at retrieve time, and retrying
would mean resubmitting. Jobs are stored under opaque gateway ids bound to the submitting key (the
master key can read all, as with `/v1/usage`), without secrets; provider credentials are resolved
from config on every poll. Cost is charged once, on the first observed success, under the usage
lock. Provider webhooks are received only when the operator opts in with a shared secret.

**Consequences.** Clients poll the gateway, never the provider. Providers can reuse job ids
(LlamaParse returns the cached job for an identical upload), so one webhook may settle several
gateway jobs. Vendor HMAC verification and automatic webhook registration remain open.

## ADR-22: One design language; the viewer renders PDF pages at build time

**Context.** The docs, landing page and viewer each had their own palette (blue in the docs,
vermilion on the landing page), and the viewer showed raw ids, eleven metric tiles per document and
full-table heatmaps; PDF pages depended on pdf.js from a CDN and often did not render.

**Decision.** `website/assets/tokens.css` is the single source of colour, type, space and shape,
described in `docs/DESIGN.md`; every surface links it first and styles only through its custom
properties. The viewer follows the language's principles (one number per view, evidence one click
away, human names with raw ids on request) and renders PDF pages to WebP at build time with
pypdfium2 (a pip wheel that works on Vercel); pdf.js remains only as a lazy fallback. Layout-box
overlays are off by default.

**Consequences.** A palette or type change is one edit. The site build needs pypdfium2 (added to
`vercel.json` and `pages.yml`); without it the build falls back to Pillow page-1 extraction.

## ADR-23: The product is renamed PuffinParse

**Context.** `liteocr` on PyPI belongs to an unrelated OCR engine, several GitHub projects already
use the name, and "OCR" undersells a tool whose modes are parse, OCR and extract. The owner's
preference, LiteParse, is a LlamaIndex product. About 110 names were checked against domains,
PyPI/npm/crates.io and web collisions.

**Decision.** The product, crates (`puffinparse-{core,cli,python,node,server}`), Python package
(`puffinparse`, native module `puffinparse._core`), Node package, CLI binary, environment variables
(`PUFFINPARSE_*`), metadata keys (`puffinparse_*`), error base class (`PuffinParseError`), the
native output format value (`"puffinparse"`) and the site (`puffinparse.vercel.app`) all use the
new name. PuffinParse had every checked domain (.com, .dev, .ai, .io) and every registry name free
and no product collision; the puffin's black, white and orange match the existing palette.

**Consequences.** Committed benchmark results, recorded provider fixtures (which contain
"LiteOCR" in document text), the CHANGELOG history and earlier ADRs keep the old name. Result files
written before the rename carry `liteocr_version`, which the CLI and site builder read as an alias.
`liteocr.vercel.app` keeps serving the same project.

## ADR-24: A puffin mark and mascot; brand imagery only in brand moments

**Context.** After the rename (ADR-23) the product had no logo: each surface improvised a different
mark (a scan line, an orange square, plain text), and the favicon was still the pre-ADR-22 blue.
The puffin's black, white and orange already matched the palette.

**Decision.** Two brand assets. The **mark** (`website/assets/mark.svg`): a puffin head in a
rounded-square tile, the beak carrying two stripes read as parsed lines; it is the favicon and sits
beside the wordmark on every surface. The **puffin** (`website/assets/puffin.svg`): a mascot holding
three document fish, used only in brand moments (landing hero, 404, empty states, social card,
README), never beside data in the tools. Both are flat SVG in existing tokens plus three brand
tokens (`--mark-tile`, `--mascot-body`, `--mascot-wing`) that lift in dark mode. A committed social
card (`og.png`) is the `og:image` for every page. Alongside, two table rules tightened: headers are
sentence case, and bold marks a best value only when it is unique as displayed.

**Consequences.** "No decorative imagery" now reads "none in the tools". Inline copies of the mark
live in `website/build.py` (`MARK`) and the viewer's `index.html`; the social card must be
re-rendered (`website/og/render.py`, Playwright) when the card, mark or mascot changes. The launch
videos still show the text wordmark until they are re-rendered.

*Amended 2026-09-25:* the mark is C2 of the explored set (kept after comparing six alternatives), and
the mascot became the waving puffin with three pages in its beak (instead of three document fish),
which says "documents" more directly. `docs/DESIGN.md` gained a Brand motion section.

## ADR-25: The benchmark data is a documented, read-only API

**Context.** Agents and scripts already read `/benchmark-results/data/` (llms.txt pointed at it),
but its paths and shapes were only described in prose, so nothing told them what was stable, and a
change to the viewer build could silently break them. Issue #20 asked for an OpenAPI description,
RFC 9727 / RFC 8631 discovery and a site QA check.

**Decision.** The files the viewer build already writes are the API; no endpoint is added and no
server runs (a remote MCP endpoint stays out of scope). `website/data_api.py` holds the OpenAPI
3.1 schemas, derived from the published files, and the RFC 9727 catalog; `website/build.py`
publishes `/openapi.json` and `/.well-known/api-catalog` and links both, plus the docs page, from
every page head. `website/qa.py` validates every published index, run and manifest against the
schemas in CI.

**Consequences.** The data layout under `/benchmark-results/data/` is now a public contract: a
renamed path or field needs a schema update (CI enforces it) and should stay backward compatible
or get a CHANGELOG entry. Schemas list the always-present keys as `required` and leave objects
open, so new fields do not break clients or CI.

## ADR-26: The playground is a static page over the gateway's jobs API

**Context.** Visitors want to try a parser on their own document before installing anything
(README roadmap, #18). The site is static on Vercel; the gateway (ADR-15, ADR-21) already holds
provider keys, budgets and an async jobs API. Running parsers for strangers costs real money and
invites abuse, and model output is untrusted text that ends up in a browser.

**Decision.** `/playground/` is a static page built by `website/build.py` with no framework. Sample
documents show committed benchmark outputs (no provider call). Live runs go from the browser to a
public gateway that serves `/v1/playground/*` (docs/SERVER.md): one upload fans out to one job per
model, and the browser polls `GET /v1/jobs/{id}`. Two ways to pay, never mixed: a **free tier** for
users signed in with Supabase (GitHub or email), behind Turnstile, a per-user daily model-page
allowance, a global daily USD budget, a per-IP rate limit, and only models at or under a list-price
ceiling; or **your own keys**, sent per request in `x-provider-key-<provider>` headers, never
stored, with jobs owned by an in-memory HMAC of the key. Supabase holds sign-in and two counters,
reached only through `security definer` functions callable by the service role. The page renders
model output with its own escaping Markdown renderer under a stricter CSP than the rest of the site.

**Consequences.** The site stays static and works without the gateway (samples only). The gateway
gains its first public surface that takes no gateway key, so it runs with the hardening defaults
and the `[playground]` limits, and the free tier stays off until Supabase, Turnstile and a budget
are all configured; free-tier spend is capped per day by
configuration, not by provider accounts. Three choices are left to the owner and are single
constants: the API origin (`PLAYGROUND_API_ORIGIN`, also in `vercel.json`'s CSP), the free-tier
price ceiling (`FREE_TIER_MAX_PRICE_PER_PAGE`, mirrored by the gateway's
`free_tier_max_price_per_page`) and the sample set (`PLAYGROUND_SAMPLES`).
Playground jobs live in the gateway's memory like other jobs, so the hosted service runs a single
instance (`deploy/cloudrun/`); the free-tier counters are shared state in Supabase.

**Launch setup (October 2026), chosen while neither product has users.**
- **Scale to zero, jobs in memory.** The page polls a run every few seconds until it finishes and
  never returns to a job afterwards, so scaling to zero cannot touch a run in progress. A restart
  (deploy, instance move, crash) fails the runs in progress; a free-tier run's reserved pages and
  spend stay counted for that day. Keeping a warm instance (about $10/month) would not prevent
  that, so it is not used.
- **Supabase project shared with the chess app.** The free plan allows two projects. The
  playground's tables and functions are confined to the `playground` schema and `playground_*`
  functions, but sign-in (users, GitHub provider, email templates, redirect URLs) is shared, and
  the gateway holds the project's secret key, which can read every table in the project.

**Revisit when:**
- **The chess app has users:** move the playground to its own Supabase project, so a compromised
  public gateway cannot reach chess data. Only today's counters live there, so nothing needs
  copying; playground users sign up again.
- **The playground has regular traffic:** keep free-tier jobs in Supabase, so a restart does not
  fail runs in progress.

## ADR-27: Finding the best model for your documents runs locally, driven by the agent

**Context.** The public benchmark ranks models on its own documents, but what a developer needs is
the model that works on theirs, at their volume, budget and data-handling rules. They already work
in a coding agent (Claude Code, Codex, Cursor) that has the MCP server (`puffinparse mcp`),
and they would rather not upload a private dataset to us. Judging the output needs reading the
pages, which the agent can do and a script cannot.

**Decision.** A workflow, `puffinparse eval`, with the same steps as ten MCP tools and a
`find_best_model` prompt that tells the agent the order: scan the folder, ask only the missing
requirements, shortlist, ask which models and how to pay, show the estimate, run, verify by hand,
recommend, open the viewer.
- **Everything runs on the user's machine.** Calls go straight from the CLI to each provider with
  the user's keys from the environment (never through the chat). Results live next to the dataset
  in `.puffinparse/runs/<id>/` as plain files (JSON, JSONL, Markdown), so a run can be resumed,
  re-analyzed, diffed and deleted with ordinary tools.
- **The shortlist is data shipped with the binary**: per-model scores condensed from the newest
  combined benchmark run (`evidence.json`, regenerated by `make evidence`, a test fails if it is
  stale), list prices from the pricing table, and a per-provider data-handling file (retention,
  zero data retention and how to get it, training use, regions, each with a source and date). Need
  categories without a benchmark split (handwriting, non-English) are flagged rather than scored.
  Providers outside the benchmark fill the list only when too few benchmarked ones pass.
- **No reference transcripts by default.** A model is judged by cross-model agreement (word and
  number F1 against every other model on the same document), failures, and verdicts the agent and
  the user record after reading the original. Agreement only picks which documents to read
  (failures first, then the largest disagreement); it is never reported as accuracy. Optional
  `.truth.md` files add real scores.
- **Spending is capped before and during a run.** A priced run needs a cap; it refuses to start
  above the estimate and stops at the cap. Running out is a resumable state, not a failure.
- **Two ways to pay, one code path.** Own keys, or `--gateway`: each document goes to a PuffinParse
  gateway (ADR-15) with one gateway key whose monthly budget caps the spend; a `402 budget_exceeded` stops
  the run like the local cap. Credits are therefore "a gateway key with a budget"; how a user buys
  one (a hosted gateway, top-ups) is outside this repo and not built.
- **The viewer is local and minimal**: an axum server on 127.0.0.1 behind a random path token,
  Host-header check and a strict CSP, vanilla JS with the playground's escaping Markdown renderer,
  serving only the run's files.
- **Anonymizing is local and conservative**: Tesseract words, pattern detectors (email, phone, card
  with Luhn, IBAN, SSN; dates and ids on request) and user-listed terms; output is image-only PDFs
  so no text layer survives; the report holds counts, never the found values.

**Consequences.** No dataset leaves the user's machine except to the providers they chose, and
there is no new hosted service to run. Agreement can mislead when most models share an error, so
the prompt makes the agent read the disagreeing documents and the report says what was checked.
The shipped evidence and data-handling facts age; they are dated, tested against the newest run,
and updated with the benchmark. Anonymizing misses names unless listed, so the tools say to check a
few pages. Image-only redacted copies change what parsers see (no text layer), so a run on them
measures OCR quality.

## ADR-28: One viewer on the website and on the user's machine; the CLI ships in the wheel

**Context.** `puffinparse eval view` started as a small separate page (ADR-27): the PDF in a browser
frame, no layout boxes, its own styles. The benchmark site already has the viewer we want people to
use, with page images, layout-box overlays, word diffs and model comparison. Two UIs meant two sets
of bugs and a local view that looked nothing like puffinparse.com. Separately, the people running
eval are mostly coding agents (Claude Code, Codex), which start tools with `uvx` or `npx` and
struggle with downloading a binary, PATH changes, admin prompts and macOS quarantine.

**Decision.** This supersedes ADR-27's "the viewer is local and minimal": the server stays as it
was, the front-end changes.
- **One front-end.** `benchmark/site/src/` (still vanilla, ADR-17) is the only viewer. The CLI
  compiles it in (`crates/puffinparse-cli/build.rs`) and `eval view` serves it with the same
  read-only data API the site's build writes (ADR-25): `data/index.json`, `data/runs/<id>.json`, the
  dataset manifest, inputs and outputs, built on the fly from the run folder. A run marked `review`
  has no ground truth, so the same views show agreement, failures and cost instead of scores, the
  diff is against another model, and the inspector has a verdict form that posts to `api/review`.
  Both modes gain a rendered/Markdown switch for outputs (the playground's escaping renderer, moved
  into the viewer).
- **Nothing from the network locally.** pdf.js 3.11.174, the same version the site loads from
  cdnjs with SRI, is vendored in `crates/puffinparse-cli/assets/pdfjs/` (checked against those
  hashes) and served from the binary. The local CSP allows the page's one inline script by hash and
  pdf.js's blob worker.
- **Overlays need the unified response**, so `eval run` saves `<doc>.json` next to each `<doc>.md`,
  as `bench run --save-outputs` does.
- **crates.io.** A published crate cannot read files outside its folder, so the release job copies
  the viewer into `crates/puffinparse-cli/viewer/` (`scripts/vendor_viewer.py`) before
  `cargo publish`; `build.rs` prefers the repository copy whenever it exists.
- **The CLI ships inside the Python wheel**, in the wheel's scripts directory, built in the same
  manylinux container as the extension (`scripts/stage_cli_for_wheel.py`). `pip install
  puffinparse` gives the command, and `uvx puffinparse mcp` / `uvx puffinparse eval view <run>`
  work with nothing installed. The GitHub Release archives stay for people who want the bare binary.
  An npm route (`npx`) can follow once the Node package is published.

**Consequences.** A fix to the viewer lands on the website and in the next CLI at once, and a
change to the data API has to keep both producers (the site build and `eval view`) in step; the
view tests cover the local one. Wheels grow by the CLI's size (about 6 MB compressed). The sdist
still builds the SDK alone. The website loads one more code path (review mode) that it never
enters.

## ADR-29: Azure OpenAI takes the deployment name as the model

**Context.** Azure OpenAI serves OpenAI models from a resource the user owns. Calls are routed by
deployment, a name the user picks (case-sensitive), not by OpenAI model id, so the registry cannot
list the valid models. `azure` already means Azure AI Document Intelligence. Azure's v1 API accepts
the same Responses API body as OpenAI at `{endpoint}/openai/v1/responses`, without an
`api-version` parameter.

**Decision.** A separate provider, `azure_openai` (alias `aoai`).
- **Model string `azure_openai/<deployment-name>`.** `ModelRef` accepts any name of 1–64
  characters from `A-Z a-z 0-9 . _ -` for providers listed in `model::DEPLOYMENT_PROVIDERS` and
  keeps its case; every other provider is still lowercased and checked against the registry. The
  registry holds one placeholder model, `<deployment>`, so the provider appears in listings, docs
  and the price table; calling the placeholder is an `input` error.
- **One implementation of the call.** The request body, document part, structured-output schema
  and response parsing are the `openai` provider's, made shareable (`openai::respond_at`) rather
  than copied; only the URL, the `api-key` header and the model name differ. OpenAI's behaviour is
  unchanged.
- **Pricing from an optional base model.** `AZURE_OPENAI_MODEL` (all calls and estimates) or
  `provider_options.base_model` (one call) names the OpenAI model a deployment runs; when it is in
  the OpenAI per-token table the call is priced at OpenAI's list price, otherwise the cost is
  unknown and `eval run` refuses the model (a spending cap cannot bound an unpriced model). The
  same base model decides `temperature` versus `reasoning`; without it neither is sent.

**Consequences.** Deployment names are not known in advance, so `puffinparse models` can neither
list nor check them: a wrong name fails at Azure with `DeploymentNotFound`. Costs are
OpenAI list prices, which can differ from Azure's rates by deployment type and region; a
`set_pricing` entry is used for estimates and for calls with no known base model, while a call with
a known base model is still costed from its token usage. `eval run` refuses an unpriced deployment,
since a spending cap cannot bound it. PDF input depends on what the deployment supports.

**Amendment (per-deployment base models).** One process-wide `AZURE_OPENAI_MODEL` priced every
deployment of an `eval run` as the same model, which is wrong when the run compares deployments of
different models, and `eval run` has no per-model `provider_options` to set `base_model` there.
Rather than add a per-model option surface to `eval run` and the MCP `run_eval` tool, the base
model is resolved per deployment, first match wins: `provider_options.base_model`; the
deployment's entry in `AZURE_OPENAI_MODEL`, which now also takes comma-separated
`deployment=model` pairs (case-sensitive names); the deployment name itself, lowercased, when it is
a model id in the openai price table; and finally the bare model in that variable (today's form, or
the one bare entry of a map). The name ranks above the bare default because it is specific to one
deployment while the default covers all of them; a deployment named after a model it does not run
needs its own `deployment=model` entry. Estimates and per-call costs use the same resolution. A malformed value is
an `input` error on a call and when `eval run` plans, never a silent "unpriced".

## ADR-30: Anonymization replaces personal data with consistent fakes and keeps the text layer

**Status:** accepted, 2026-11-30.

**Context.** `eval anonymize` drew black boxes into image-only copies. Every copy became a scan,
which changes what a parser is tested on (digital PDFs and scans parse very differently), the boxes
destroyed the values a user most needs extracted correctly, and the run still had no ground truth:
`eval analyze` could only say where models disagree.

**Decision.**
- Replace mode is the default. Each detected value is swapped for a fake derived from a per-output
  key and the real value (SHA-256), so the same value gets the same fake everywhere, while the fake
  reveals nothing without the key. Fakes keep the original's shape and are chosen never to be real
  (9xx SSNs, 555-01xx phone numbers, test card prefixes with valid check digits, `example.*`
  emails). Names are replaced word by word, so variants of one name agree.
- Digital PDFs are edited with MuPDF's `mutool`, run as a separate program like poppler and
  Tesseract: a redaction removes the original characters and the fake is written at the same
  baseline in the closest standard font. A document goes through the OCR route instead, and is
  flattened to pixels, when its text layer cannot be trusted to show what the page shows: any page
  without a text layer, with invisible text (an OCR layer over a scan), with an image covering more
  than 30% of it, turned (`/Rotate`) or with text that does not run left to right, or a document
  with optional layers. When in doubt, the OCR route.
- Every inserted fake is written as a benchmark `present` rule in `<copy>.answers.json`; `eval
  analyze` scores each model against it with the benchmark's rule checker (`known_answers`).
- Detection stays local: patterns plus the user's typed terms (a terms file can give names per
  document). The agent reviews the *copies* with `document_text` and adds what it finds; it reads the
  originals only if the user allows it. The real-to-fake mapping stays in the output's hidden
  folder, and no tool result contains a real value.
- Redact mode remains for users who want image-only copies or have no MuPDF.

- Every copy is checked before it is kept (fail closed). Each real value replaced in it and each
  term given for it (single name words of people and households where written Capitalised or ALL
  CAPS; firms, addresses and other terms whole and as pairs of adjacent distinctive words) is
  searched for on word boundaries in the copy's text layer over an area far larger than the page,
  MuPDF's text extraction, Tesseract OCR of every rendered page, and every string and metadata
  stream of the decompressed file. A text-route copy that fails is redone through the OCR route
  (the value was in an image, say); a copy that still fails is deleted with its answer key, and
  the document is reported as skipped with the channel that failed, never the value. Passing
  copies are reported `verified`.
- The text-route edit also removes text outside each page's crop box, every annotation, and the
  document's Info, XMP, outlines, names (attachments, JavaScript), forms, structure tree and other
  catalog extras; documents with nothing to replace go through the same pass.
- Copies are named `doc-0001.pdf`, `doc-0002.pdf`, ...; the original-to-neutral table is in the
  private state folder (0700, files 0600) and `--update` keeps each document's id. Reports and tool
  results name only the neutral ids.
- Fakes are injective (no fake word or value is handed to two real ones), never one of the run's
  real name words, never equal to the value (non-ASCII letters and digits become ASCII ones; when
  no different fake can be made the document fails), and a first name alone keeps the first-name
  fake of the full name. The fakes handed out are saved for `--update`. Answer keys hold only
  distinctive fakes (names of four characters or two words, never a real value, never a word that
  is also on the page) and are scored on word boundaries.

**Consequences.** Replace mode needs `mutool`, poppler (`pdftotext`, `pdftoppm`) and Tesseract
installed: the check renders and OCRs every copy, which roughly doubles the local work per
document. Fakes are written in standard fonts, so a copy can differ slightly in look from the
original; the text and layout a parser sees are kept. MuPDF's own reading order places the fakes at
the end of each page's text (poppler and layout-based parsers read them in place); inserting them
at the original's position in the content stream is a later improvement. Known limits: the OCR
channel can misread text (so a value in an image can pass unseen) and cannot read text in a script
Tesseract has no model for, which is why the agent's review of a few copies stays part of the
workflow; fakes overflow when an email address is much shorter than any fake; a single common
word of a firm or address alone is not checked (it would fail most documents); capitalised
ordinary words equal to a name part ("Price" of "Jane Price") are replaced too; more documents take
the OCR route than before, losing their text layer.

## ADR-31: The Python SDK supports the oldest CPython that CI can still test

**Status:** accepted, 2026-12-02.

**Context.** The SDK required Python 3.9 and its wheels were `abi3-py39`. Python 3.9 reached end of
life in October 2025, and GitHub's Ubuntu 26.04 runners have no 3.9 build for `actions/setup-python`,
so the CI job for the minimum version failed on every pull request without testing anything.

**Decision.** The minimum is the oldest CPython that `actions/setup-python` still provides on
`ubuntu-latest`, and CI tests that minimum plus a current version. Today that is 3.10:
`requires-python = ">=3.10"`, pyo3 `abi3-py310`, ruff `py310`, mypy `python_version = "3.10"`, CI
matrix `3.10` and `3.12`. When the runner drops a version, the minimum moves with it in a minor
release, with a changelog entry.

**Consequences.** Users on Python 3.9 stay on 0.1.x (pip picks the last release whose
`requires-python` allows them). Python 3.10 itself reached end of life in October 2026, so the next
step to 3.11 is expected when the runner image drops 3.10. Code may use 3.10 features (`zip(strict=)`,
`collections.abc` generics); `Optional`/`Union` stay allowed by the ruff configuration.

## ADR-32: Supply-chain checks run on every pull request; releases need a maintainer

**Status:** accepted, 2026-12-02.

**Context.** The release workflow publishes to PyPI, GHCR and GitHub Releases on any `v*` tag.
Nothing stopped a collaborator or an installed GitHub App with write access from pushing such a
tag, `main` accepted direct pushes, and the `pypi` environment had no approval step. Dependabot
reported known CVEs but nothing in CI failed on them, checked licences before release time, or
looked at the workflows. A first scan found eight RustSec advisories in `Cargo.lock` (rustls,
rustls-webpki, webpki-root-certs, tokio, url, ctutils), all fixed by compatible updates, and
cache-poisoning and credential-persistence findings in the workflows.

**Decision.** Use free tools only.
- Repository settings: `v*` tags can only be created, moved or deleted by repository admins;
  the `pypi` environment accepts deployments only from `v*` tags and only after a maintainer
  approves; `main` changes only through pull requests.
- CI (`supply-chain.yml`): `cargo-deny` for advisories, yanked crates, licences and sources
  (`deny.toml`); dependency review on pull requests; `zizmor` for the workflows, failing at
  medium severity and above.
- Package installs in `ci.yml` go through Socket Firewall Free (`SocketDev/action`,
  `firewall-free`). The Socket GitHub App (free plan) comments on dependency changes in pull
  requests.
- Release builds use no `rust-cache`, `sccache` or npm cache, and no checkout keeps the token.

**Consequences.** Releases are slower without build caches, and each one waits for a click on the
`pypi` approval. Socket Firewall is not open source and CI now depends on it being reachable; if
it becomes a problem the `sfw` prefixes can be dropped without touching anything else. `chrono` is
flagged unmaintained (RUSTSEC-2026-0543) and is ignored in `deny.toml` until it is replaced. A new
advisory against an existing dependency turns CI red on unrelated pull requests until it is
updated or explicitly ignored with a reason.


## ADR-33: The anonymizer's edit replaces what its check reads; phones need a phone shape

**Status:** accepted, 2026-12-02.

**Context.** Copies of digital statements and tax forms failed ADR-30's final check far more often
than they leaked. The phone rule joined two to six neighbouring numeric words of 8 to 15 digits, so
table columns side by side became "phone numbers"; the text edit read only MuPDF's words while the
check also reads poppler's text and OCR, which split and join words differently; a single line of
sideways margin text sent a whole form through OCR; and a name list too long to pass as terms had
no place to go.

**Decision.**
- A phone number is a North American number in a phone shape (`(ddd) ddd-dddd`, `ddd-ddd-dddd`,
  `ddd.ddd.dddd`, `ddd ddd dddd`, ten plain digits, optionally after a country code 1) or an
  international number written with `+` and 8 to 15 digits; never a word with a thousands comma or
  a two-digit decimal part, never more than four words. Edit and check share the rule. Cards need a
  card grouping; an account number may be printed in up to four groups after its cue word.
- The edit runs the detectors and terms over the texts the check reads, and replaces every known
  value (those values, an earlier attempt's, and what the check looks for in the terms) wherever a
  page's words spell its letters and digits, across word and line breaks, with the same fake. The
  OCR redo and repair pass get the same values; the check also looks for values the original's text
  layer held.
- Turned text routes a document to OCR only when it holds a value or a term. Routing stays per
  document: mixing edited text pages with flattened pages in one copy is left for later.
- A roster (terms-file format) gives each document the entries that occur in it as terms; the check
  looks for every multi-word roster entry in every copy, never single words.
- `verified` means none of the values and terms the copy was given is readable in it. Failures name
  the channel, kind and a value-free shape; `--debug` keeps failed copies in the private folder.
- A value no fake of the usual kind exists for gets a generic fake of the same shape, never equal
  to it and never another value's fake, instead of failing the document (this replaces the
  corresponding point of ADR-30).

**Consequences.** Every common North American grouping (3-3-4 with any mix of `-`, `.`, space or
none, brackets, a leading `1`) and seven-digit local numbers written with `-` or `.` are phones;
other national formats must be written with `+` or listed as terms. Fewer copies fail and more
keep their text layer. A roster name OCR misreads ("lvan" for "Ivan") is not found in a scan, as with
any term. Changing the roster redoes every document on `--update`.
