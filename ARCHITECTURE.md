# Architecture

A correctness-first matching-engine library with a small local demo API/UI. The diagrams below use the C4 levels (context, containers, components, runtime) so the matching boundary is easy to review in isolation.

References: [C4 model](https://c4model.com/), [Polymarket](https://docs.polymarket.us/api-reference/orders/overview) (YES/NO pricing), [Coinbase](https://docs.cdp.coinbase.com/exchange/concepts/matching-engine) (price-time priority, maker fills), [FIX](https://www.fixtrading.org/online-specification/order-state-changes/) (exec-type vs order-status), [LMAX Disruptor](https://lmax-exchange.github.io/disruptor/) (single-writer).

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
        Gate["Serialized Access<br/>Mutex-guarded MarketRouter"]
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

These hold after every event and are each pinned by a test:

| Invariant | Test |
| --- | --- |
| Resting book is never crossed (`best_bid < best_ask`) | `resting_book_is_never_crossed` |
| Deterministic replay (same input → identical output) | `replay_is_deterministic` |
| Command-log replay reproduces live state | `command_log_replay_matches_live` |
| Matches an independent O(n) reference book | `optimized_engine_matches_independent_reference` |
| Event idempotency (same `event_id` → cached, no mutation) | `duplicate_event_is_stable` |
| Maker-price execution (trade prints at resting price) | `maker_price_execution_uses_resting_order_price` |
| Owner-only cancel | `cancel_requires_owner` |
| Terminal orders reject cancel without mutation | `cancel_terminal_order_rejects_without_mutation` |

Single-writer and no-float discipline are structural: all mutation flows through `Engine::process`/`expire`, and prices/sizes are integer `u128` with checked slippage math.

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
| README follow-ups and trade-offs | Done | README *Design and trade-offs*, *Code-review flags*, *With more time*, and *Scaling notes* |
