# Architecture

A correctness-first matching-engine library with a small local demo API/UI. Diagrams follow the C4 idea of separating system context, containers, components, and runtime flow so the matching boundary is easy to review in isolation.

Reference points:

- [C4 model](https://c4model.com/) for diagram scope and hierarchy.
- [Polymarket order model](https://docs.polymarket.us/api-reference/orders/overview) for YES/NO complementary pricing.
- [Coinbase matching engine](https://docs.cdp.coinbase.com/exchange/concepts/matching-engine) for price-time priority and maker-price fills.
- [FIX order state changes](https://www.fixtrading.org/online-specification/order-state-changes/) for separating execution type from order status.
- [LMAX Disruptor](https://lmax-exchange.github.io/disruptor/) for the single-writer design principle.

## C1: System Context

```mermaid
flowchart LR
    User["Reviewer / Demo User"]
    Json["Ordered JSON Event Stream"]
    System["Binary Outcome Orderbook<br/>Rust matching engine + local demo UI"]
    Result["Execution Results<br/>rested, trade, cancel, expire, reject"]
    Snapshot["Book Snapshots<br/>YES/NO logical books + canonical YES book"]

    User -->|"submits events or batches"| System
    Json -->|"create / cancel payloads"| System
    System -->|"deterministic EngineResult"| Result
    System -->|"read-only inspection"| Snapshot

    Risk["Auth, risk, funds, settlement, WAL<br/>explicitly out of scope"]
    System -. "handoff boundary" .-> Risk
```

## C2: Runtime Containers

```mermaid
flowchart TB
    Browser["Browser<br/>local test UI"]

    subgraph Process["demo-ui process"]
        Api["Axum HTTP API<br/>/events, /batch, /expire, /snapshot, /trades"]
        Gate["Serialized Access<br/>Arc<Mutex<MarketRouter>>"]
        Router["MarketRouter<br/>global sequence, event cache,<br/>order_id to market_id index"]
        Engine1["Engine market 1<br/>single-writer book"]
        EngineN["Engine market N<br/>bonus routing path"]
    end

    subgraph Library["binary_outcome_orderbook library"]
        Types["Typed Event Model<br/>serde JSON, u128 fixed point"]
        Commands["EngineCommand Log<br/>order events + explicit expiry"]
        Reports["Execution Reports<br/>ExecType + OrderStatus + Trade"]
    end

    Browser -->|"HTTP JSON"| Api
    Api --> Gate --> Router
    Router --> Engine1
    Router --> EngineN
    Api -->|"deserialize / serialize"| Types
    Engine1 --> Commands
    Engine1 --> Reports
    EngineN --> Commands
    EngineN --> Reports

    Disk["No database / WAL<br/>in-memory only"]
    Commands -. "production follow-up" .-> Disk
```

## C3: Matching Engine Components

```mermaid
flowchart LR
    Event["OrderEvent<br/>Create / Cancel"]
    Validate["Validation<br/>market, ids, price bounds,<br/>size, TIF, duplicates"]
    Canon["Canonicalizer<br/>YES BID p = bid p<br/>NO BID q = ask 1-q"]
    Guard["Pre-Match Guards<br/>self-trade, post-only,<br/>FOK depth check"]
    Match["Matching Loop<br/>best price first,<br/>FIFO inside level"]
    Book["Order Book State<br/>BTreeMap price levels<br/>VecDeque FIFO queues<br/>HashMap orders"]
    Outcome["EngineResult<br/>reports, trades, final status"]
    Replay["Replay State<br/>event cache, expiry cache,<br/>command log"]

    Event --> Validate --> Canon --> Guard --> Match
    Match <--> Book
    Match --> Outcome
    Validate --> Outcome
    Guard --> Outcome
    Outcome --> Replay
```

## Runtime Flow

```mermaid
sequenceDiagram
    participant C as Client/UI
    participant A as Axum API
    participant R as MarketRouter
    participant E as Engine
    participant B as Book State

    C->>A: POST /events OrderCreate
    A->>R: process(OrderEvent)
    R->>R: check duplicate event_id
    R->>E: process_with_sequence(event, global_sequence)
    E->>E: validate fields and price bounds
    E->>E: canonicalize YES/NO to YES-price book
    E->>E: self-trade, post-only, FOK checks
    loop while taker has leaves and book crosses
        E->>B: read best crossing price level
        B-->>E: maker order by price-time priority
        E->>B: update maker/taker leaves
        E->>E: emit maker-price trade and reports
    end
    E->>B: rest GTC/GTD residual or expire IOC/MARKET residual
    E-->>R: EngineResult
    R-->>A: EngineResult
    A-->>C: JSON result
```

## Invariants

The engine is structured so the following invariants hold after every event. They are asserted by either unit or property tests:

1. **Resting book is never crossed.** After any event, `best_canonical_bid < best_canonical_ask`. Asserted by `resting_book_is_never_crossed` (property test).
2. **Deterministic replay.** Two engines fed the same event sequence produce byte-identical `EngineResult`s and snapshots. Asserted by `replay_is_deterministic`.
3. **Command-log replay reproduces live state.** Replaying `command_log()` yields the same snapshot as the live engine. Asserted by `command_log_replay_matches_live`.
4. **Independent reference equivalence.** For random event streams the optimised engine and a naive O(n) reference produce the same snapshots after every event. Asserted by `optimized_engine_matches_independent_reference`.
5. **Event idempotency.** Re-submitting the same `event_id` with the same payload returns the cached `EngineResult` and does not mutate state. Asserted by `duplicate_event_same_payload_replays_cached_result` and the proptest `duplicate_event_is_stable`.
6. **No-float discipline.** All prices, sizes, and slippage arithmetic are integer `u128` with checked arithmetic on the slippage path; the only float-adjacent code is rendering in the JS UI.
7. **Maker-price execution.** A trade's `yes_price` is always the resting maker's canonical price. Asserted by `maker_price_execution_uses_resting_order_price`.
8. **Single-writer.** All mutation flows through `Engine::process` (or `Engine::expire`). The library exposes no other mutators; the `MarketRouter` adds no internal concurrency.
9. **Owner-only cancel.** A cancel from a non-owner is rejected with `WrongUser` without mutating the resting order. Asserted by `cancel_requires_owner`.
10. **Terminal orders are immutable.** A cancel against a `Filled`, `Canceled`, `Expired`, or `Rejected` order is rejected with `TerminalOrder`. Asserted by `cancel_terminal_order_rejects_without_mutation`.

## Requirement coverage

| Brief requirement | Status | Implementation evidence |
| --- | --- | --- |
| Rust library crate | Done | `Cargo.toml`, `src/lib.rs` |
| Ordered JSON create/cancel events | Done | `OrderEvent`, `OrderCreate`, `OrderCancel`; `tests/json_contract.rs` |
| Single binary-outcome market | Done | `Engine` defaults to market `1`; router is a bonus wrapper |
| LIMIT rests if residual remains | Done | GTC/GTD residuals are inserted into the book |
| MARKET consumes liquidity at defined price and does not rest | Done | MARKET uses the submitted price as an effective limit; residual is expired or rejected |
| YES/NO inverse semantics | Done | Canonical YES-price projection covers all four outcome/side forms |
| Same-outcome and inverse matching | Done | Tests cover YES bid vs YES ask and YES/NO inverse crosses |
| Single taker can match many makers | Done | Matching loop continues until taker fills or book no longer crosses |
| Every event yields a result | Done | `EngineResult` includes kind, status, reason, reports, and trades |
| `post_only` bonus | Done | Crossing post-only LIMIT rejects before matching |
| LIMIT expiration bonus | Done | GTD plus explicit `expire(now_ms)` |
| Market slippage bonus | Done | `max_slippage_bps` widens effective market limit only when nonzero |
| Criterion benchmark bonus | Done | `benches/core.rs` |
| Multi-market routing bonus | Done | `MarketRouter` routes events to per-market single-writer engines |
| README follow-ups and trade-offs | Done | README *Trade-offs*, *Things I'd flag in code review*, *Operational notes*, and *Production follow-ups* sections |

## Main trade-off

`BTreeMap<Price, VecDeque<OrderId>>` is not the production choice forever. It was chosen here because the evaluator can audit price ordering and FIFO behaviour directly. If profiling demanded lower latency, the next step would be stable order handles plus intrusive queues or tick-indexed price levels, preserving the same tests and canonical matching contract.
