# AGENTS.md

Guidance for AI coding agents (and humans) working in this repo. Tool-agnostic;
`CLAUDE.md` points here.

## What this is

`lofty` — a Rust CLI for the [Lofty](https://www.lofty.ai) fractional
real-estate marketplace API. A thin, Lofty-specific layer over the shared
[`cli-common`](https://github.com/piekstra/cli-common) `pk-cli-*` crates (auth,
http, config, secrets, self-update, mcp), pinned to tag **v0.56.0**. This repo owns only
the Lofty commands and their DTOs.

## Build, test, lint

```console
make verify     # fmt-check + clippy -D warnings + tests + smoke — the CI gate
make test       # unit + integration
make build      # debug build
cargo run -- --profile <NAME> rewards programs
```

Run `make verify` before considering a change done — it's exactly what CI runs.

## Layout

- `src/main.rs` — clap command tree, arg validation, exit-code mapping.
- `src/commands/*.rs` — one module per top-level command (properties, orders,
  account, rewards, amm, quote, api, catalog). Each renders a human table and a
  `--json` DTO.
  - `quote` holds the mutating quote primitives (mechanism only — the caller
    supplies target prices; the CLI never decides where to quote). They are a
    **dry run unless `--execute`**, and enforce shared rails before sending:
    never cross the market, never exceed cover, never go under `minContracts`,
    stay inside the reward band, and touch only the sides given a price, so one
    side can never be orphaned into a non-earning position.
  - `competitiveness.rs` holds the pure report logic behind
    `orders competitiveness` (distance to fill and to competing orders);
    `orders.rs` only fetches open orders and books.
  - `book.rs` owns order-book parsing (both envelopes) and the "book without
    my own orders" rule, shared by `quote`'s never-cross rail, `orders
    competitiveness`, and `rewards`.
  - Open orders come only from `orders::open_orders` (the `all=true` list,
    filtered client-side): the `?propertyId=` query reports a partially filled
    order's original quantity.
  - `portfolio.rs` holds the pure report logic behind `account portfolio`
    (holdings weighted by location, property, and rent); `account.rs` only
    fetches its inputs.
- `src/mcp.rs` — `lofty mcp`, the read-only tools (cli-common `DESIGN.md` §1.9). A tool
  reaches Lofty only through `Reads`, whose one method is a `GET`: **never give a tool a
  write**, whatever the CLI can do. A new path goes on the list in `src/mcp/tests.rs`, a new
  tool in `packaging/mcpb/manifest.json` (which `tests/packaging.rs` checks) and in
  `claude-plugins`, and all definitions together stay under 8,000 characters. Provider
  fields go through the checked readers there, so a wrong type is an error, never a zero.
- `src/client.rs` — HTTP against the SDK surface (`/public/v1`) and the internal
  website API (`--internal`, `/prod`).
- `src/config.rs` — non-secret config, including the `profiles`; the API key is never in it.
- `src/profile.rs` — profiles (cli-common `DESIGN.md` §2.5): where a profile's key lives
  (vault entry `<storage name>/api-key`, or the pre-profiles keychain item `api-key` for the
  profile that adopted it; `StoredProfile::storage` stays through a rename, so never build a
  key from the profile's name), per-profile settings (`username`), and the `profiles` command's
  `ProfileHost`. **Every config write goes through `profile::update`** (cli-common's locked
  `ConfigStore::update`, plus the copy of a config from before profiles), never `load` then `save`: do keychain,
  network and prompt work first, then check again in the closure what it relied on. `lofty mcp` serves one account named at its start: `--profile <NAME>`,
  or `--key-from-env <VAR>`, which is how the `.mcpb` passes its key. With neither or both
  it does not start, and no environment variable is read unless that flag names it. A server
  holds one `Keys::for_server` (bounded keychain reads), and never repeats what
  `--key-from-env` was given: it may be a key.
- `src/catalog.rs` — the observed endpoint inventory (a static harvest of the
  website bundle; never live-verified, and records no HTTP method).
- `tests/` — offline contract/shape tests + `tests/fixtures/` (see its README);
  `mcp_stdio.rs` drives the real binary against a stub of the API, `mcp_http.rs` the
  `--http` path, and `packaging.rs` the `.mcpb` manifest.
- `docs/api.md` — the two API surfaces (SDK vs internal) and the auth boundary
  between them, plus the traps: notably that a gated route and a nonexistent one
  return identical `403`s, so this API cannot be probed for route discovery and
  `catalog` entries cannot be confirmed that way.

## Conventions (do not break these)

- **`--json` on every command**, emitting one DTO tagged with a `schema` field
  (e.g. `"schema":"rewards-programs/v1"`). Human output → stdout as a table;
  diagnostics → stderr. Keep the human and JSON paths in sync. A breaking DTO
  change bumps the `/vN` suffix.
- **`--profile <NAME>` is required** on every command that touches an account (every
  Lofty API read needs a key): `main.rs`'s `needs_profile` lists them, and `require` runs
  before any argument check that could reach the keychain or the network. No default, no
  environment variable, a lone profile never picked. Profile-free: `--help`, `--version`,
  `info`, `profiles`, `config path|show`, `config set|unset base_url`, `catalog`,
  `api --internal`, `self-update`, `completions`, `mcp --list-tools|--new-token`.
- **Exit codes:** 0 ok · 1 other failure, e.g. the profile was removed while the
  command worked on its key · 2 usage · 3 auth · 4 not found · 5 upstream, or the
  config or key lock stayed held · 6
  confirmation required. Validate args and confirm **before** touching the
  keychain or network (so `--help`/bad-args never prompt or hang).
- **Read-only by default.** Mutations (`orders create/cancel`, `amm swap`)
  prompt for confirmation and require `--force` to run non-interactively (exit 6
  otherwise). Writes carry an automatic `Idempotency-Key`.
- **Secrets** come from the vault (its key in the OS keychain), the keychain or stdin, or for `lofty mcp` alone an environment
  variable (the one `--key-from-env` names, and `$LOFTY_MCP_TOKEN` for `--http`'s bearer
  token) — never argv, never logs,
  never a file in the repo.

## Safety & privacy (this ships to a public repo and trades real money)

- Never commit an API key, real account id, balance, address, or any PII.
- `tests/fixtures/account/` are **sanitized** — dummy ids (`01SAMPLE…`) and
  amounts, never a real account capture. `public/` and internal market fixtures
  hold real *public* marketplace data only. Any new fixture must scrub account
  ids, balances, and amounts to dummies.
- Mutating commands move real money; treat any change to their confirmation /
  `--force` handling as safety-critical.

## Releasing

Bump `version` in `Cargo.toml` and `packaging/mcpb/manifest.json`, add to `CHANGELOG.md`,
merge, and push a `v<version>` tag. The release workflow builds the tarballs `self-update`
finds and the `.mcpb`, and publishes once all of them are there. A pull request that touches
the dependencies or the packaging runs the same builds as a dry run.

## Definition of done

`make verify` green, tests cover the change, `--json` and human output both
updated, no secrets/PII in the diff, and mutations still confirm + honor
`--force`.
