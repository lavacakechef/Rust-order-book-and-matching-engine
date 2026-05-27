# Binary Outcome Orderbook Matching Engine

A correctness-first Rust implementation of a binary-outcome prediction-market orderbook and matching engine.

The engine ingests ordered create/cancel events for a single market, normalises YES/NO orders into one canonical YES-price book, matches by strict price-time priority, and emits a deterministic `EngineResult` for every event.

See [ARCHITECTURE.md](ARCHITECTURE.md) for C4 diagrams, the matching pipeline, and the invariants the engine guarantees.

## Run

```bash
cargo test --all                       # unit, property, integration, JSON-contract tests
cargo bench --no-run                   # compile-check the criterion benches
cargo run --bin demo-ui -- --port 3000 # optional local UI
```

`demo-ui` binds to `127.0.0.1` by default. Use `--host` only on trusted networks. Open `http://127.0.0.1:3000` to submit orders, cancels, batches, and expirations and inspect both the four logical books (YES/NO bids/asks) and the canonical YES-price book.

## Design

- **Single-writer per market.** `Engine::process(OrderEvent) -> EngineResult` is the only mutation surface. `MarketRouter` owns one `Engine` per market and serialises events into the relevant book.
- **No floats anywhere.** Prices and share sizes are `u128` wei-scale values with `ONE = 1e18`. Slippage arithmetic uses checked multiplication and addition, returning `RejectReason::Overflow` rather than wrapping.
- **Canonical YES-price projection.** Every order is mapped to a single canonical YES-priced book before matching:
  - `YES BID p`  ↔ canonical bid `p`
  - `YES ASK p`  ↔ canonical ask `p`
  - `NO  BID q`  ↔ canonical ask `1 − q`
  - `NO  ASK q`  ↔ canonical bid `1 − q`
- **Match condition.** Best canonical bid crosses best canonical ask.
- **Execution price.** Resting maker's canonical YES price. Each `Trade` and `ExecutionReport` also reports the original outcome-relative display price for both parties.
- **Data structures.** `BTreeMap<Price, VecDeque<OrderId>>` for ordered price levels with FIFO inside each level, plus `HashMap<OrderId, OrderRecord>` for order state and `HashMap<EventId, _>` caches for idempotency.
- **Self-trade prevention.** Default policy is *cancel-new-on-cross*: if the incoming taker would cross any of its own resting orders the entire taker is rejected before any fill.

## Supported behaviour

| Capability                          | Status |
| ---                                 | ---    |
| LIMIT and MARKET orders             | ✓      |
| GTC, IOC, FOK, GTD                  | ✓      |
| `post_only` (rejects if crossing)   | ✓      |
| MARKET as non-resting effective-limit sweep; residual cancelled | ✓ |
| `max_slippage_bps` widening (MARKET only; `0` ⇒ no widening) | ✓ |
| Deterministic `event_id` idempotency (cached result on replay, conflict reject on payload diff) | ✓ |
| Owner-only cancel                   | ✓ |
| Explicit GTD expiry via `Engine::expire(now_ms)` | ✓ |
| Replayable `EngineCommand` log (creates + cancels + expiries) | ✓ |
| Multi-market routing with globally unique order IDs | ✓ |
| Criterion bench targets             | ✓ |

## Test strategy

- **Unit tests** lock in every behaviour from the brief including the three example match pairs.
- **Property tests** (`tests/properties.rs`) compare the engine against an independent reference-book implementation that does naive O(n) matching. The reference is the single most useful artifact for correctness review.
- **Replay determinism** is asserted both as a property test and via `Engine::replay_commands` / `MarketRouter::replay_commands` reconstructing the same snapshot from the command log.
- **Crossed-book invariant** (`best_bid < best_ask`) is asserted after every event in a property test.
- **JSON contract** tests deserialise the exact event payload from the brief and a string-encoded variant.
- **Axum integration** tests cover the batch endpoint, oversize body rejection, reset, and market-scoped routing.

## Trade-offs

- This is intentionally not a lock-free HFT engine. The core is single-writer and deterministic because correctness and replayability are the primary evaluation axes.
- `BTreeMap` was chosen for clarity of price ordering and FIFO behaviour during review. A production engine would profile this against an arena with intrusive queues, a flat tick array, or a cache-aware tree before locking in the data structure.
- Persistence, WAL/replay infrastructure, risk/funds checks, authentication, and settlement are out of scope for this take-home.
- Cancel/replace is documented as a production follow-up rather than implemented; doing it correctly requires explicit priority-loss rules.
- The router holds one single-writer engine per market. It does not merge books or add locks inside matching.
- The demo HTTP API is intentionally local and unauthenticated. It has a health endpoint and a 1 MiB JSON body limit, but it is not an Internet-facing exchange gateway.

## Things I'd flag in code review

- **GTD expiry is explicit, not timer-driven.** Callers (or an external scheduler) must invoke `expire(now_ms)`. This is intentional — it keeps the engine deterministic and replayable — but a real deployment needs a scheduler that fires on the price-time boundary.
- **Rejected creates are persisted with terminal status.** This prevents `order_id` reuse after a rejection at the cost of every rejected create occupying one `HashMap` slot until shutdown.
- **MARKET semantics consume "at the defined price"**, matching the brief wording. A MARKET without a defined price would need a different design (e.g. derive a synthetic limit from the best opposite level).
- **Self-trade prevention implements only one policy** (cancel-new-on-cross). Production exchanges expose multiple modes such as cancel-oldest, cancel-both, and decrement-and-cancel.
- **Trade IDs are scoped per market.** `MarketRouter` does not synthesise a globally unique trade ID across markets; consumers joining trades across markets must include `market_id` in the key.
- **JS UI serialises large integers as strings** to avoid JavaScript `Number.MAX_SAFE_INTEGER` precision loss.

## Operational notes

- **In-memory only.** `event_cache`, `expire_cache`, `event_log`, `command_log`, `trades`, and `reports` all grow without bound. A long-running process needs either bounded retention (eviction by sequence or age) or durable spillover before the working set exceeds RAM. This is an intentional take-home simplification, not a feature.
- **Mutex poisoning is fatal.** The Axum demo wraps the router in `Arc<Mutex<MarketRouter>>` and `.expect("router lock")`s on every handler. A panic inside any handler will poison the mutex and 500 every subsequent request until restart. Acceptable for the demo; replace with a `parking_lot::Mutex` or a `tokio::sync::Mutex` plus explicit poison handling in production.
- **Engine vs router command log split.** When `MarketRouter` drives an `Engine`, the router's command log is the canonical replay source. The per-engine `command_log` is *not* updated for router-routed expiry events; replay through `Engine::replay_commands` is only supported when the engine is used standalone.

## Production follow-ups

- Durable on-disk command log with an explicit fsync policy, state-hash checksums, periodic snapshots, and crash-recovery tests.
- Intrusive price-level queues with stable order handles for O(1) middle cancel.
- FIX or gRPC gateway and a market-data fan-out stream.
- Risk reservation and a settlement handoff contract.
- Expanded STP modes: cancel-oldest, cancel-newest, cancel-both, decrement-and-cancel.
- Live observability: latency histograms, reject-rate panels, replay-divergence alarms.
- Action SHA pinning, signed release artifacts, and deployment-specific secret scanning before any public release.

## Repository hardening

- CI runs `cargo fmt --all --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all --locked`, `cargo bench --no-run`, and `rustsec/audit-check`.
- Dependabot is configured for `cargo` and `github-actions` updates.
- `SECURITY.md` defines the private vulnerability-reporting expectation.
