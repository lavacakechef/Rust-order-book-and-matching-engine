# Architecture

A correctness-first matching-engine library with a small local demo API/UI. The diagrams below use the C4 levels (context, containers, components, runtime) so the matching boundary is easy to review in isolation.

References: [C4 model](https://c4model.com/), [Polymarket](https://docs.polymarket.us/api-reference/orders/overview) (YES/NO pricing), [Coinbase](https://docs.cdp.coinbase.com/exchange/concepts/matching-engine) (price-time priority, maker fills), [FIX](https://www.fixtrading.org/online-specification/order-state-changes/) (exec-type vs order-status), [LMAX Disruptor](https://lmax-exchange.github.io/disruptor/) (single-writer).

## C1: System Context

```mermaid
flowchart LR
    User["Reviewer / demo user"]
    Json["Ordered JSON<br/>create / cancel events"]
    System["Binary Outcome Orderbook<br/>matching engine + demo UI"]
    Result["Execution results<br/>rested · trade · cancel · expire · reject"]
    Snapshot["Book snapshots<br/>YES/NO views + canonical book"]
    Risk["Auth · risk · funds<br/>settlement · WAL"]

    User -->|"submits events"| System
    Json -->|"create / cancel"| System
    System -->|"EngineResult"| Result
    System -->|"read-only"| Snapshot
    System -. "handoff, out of scope" .-> Risk

    classDef sys fill:#2457c5,stroke:#1b3f8f,color:#ffffff;
    classDef io fill:#eaf0fb,stroke:#2457c5,color:#15202b;
    classDef ext fill:#f1f3f5,stroke:#868e96,color:#15202b;
    classDef oos fill:#fbeaea,stroke:#c0392b,color:#7b241c,stroke-dasharray:4 3;
    class System sys;
    class Result,Snapshot io;
    class User,Json ext;
    class Risk oos;
```

## C2: Runtime Containers

```mermaid
flowchart TB
    Browser["Browser · local test UI"]

    subgraph Process["demo-ui process"]
        direction TB
        Api["Axum HTTP API<br/>/events · /batch · /expire · /snapshot · /trades"]
        Gate["Mutex-guarded MarketRouter<br/>serializes every request"]
        Router["MarketRouter<br/>global sequence · idempotency cache<br/>order_id → market index"]
        Engine1["Engine · market 1<br/>single-writer book"]
        EngineN["Engine · market N<br/>routing path"]
    end

    subgraph Library["binary_outcome_orderbook library"]
        direction TB
        Types["Typed event model<br/>serde JSON · u128 fixed point"]
        Commands["Command log<br/>orders + explicit expiry"]
        Reports["Execution reports<br/>exec-type + status + trade"]
    end

    Disk["No database / WAL<br/>in-memory only"]

    Browser -->|"HTTP JSON"| Api
    Api --> Gate --> Router
    Router --> Engine1 & EngineN
    Api -. "serialize" .-> Types
    Engine1 --> Commands & Reports
    EngineN --> Commands & Reports
    Commands -. "production follow-up" .-> Disk

    classDef core fill:#2457c5,stroke:#1b3f8f,color:#ffffff;
    classDef sup fill:#eaf0fb,stroke:#2457c5,color:#15202b;
    classDef ext fill:#f1f3f5,stroke:#868e96,color:#15202b;
    classDef oos fill:#fbeaea,stroke:#c0392b,color:#7b241c,stroke-dasharray:4 3;
    class Router,Engine1,EngineN core;
    class Api,Gate,Types,Commands,Reports sup;
    class Browser ext;
    class Disk oos;
```

## C3: Matching Engine Components

```mermaid
flowchart TB
    Event["OrderEvent<br/>create / cancel"]
    Validate["Validation<br/>ids · price bounds · size · TIF · duplicates"]
    Canon["Canonicalize<br/>YES/NO → one YES-priced book"]
    Guard["Pre-match guards<br/>self-trade · post-only · FOK depth"]
    Match["Matching loop<br/>best price first · FIFO in level<br/>maker-price execution"]
    Book[("Book state<br/>BTreeMap levels · VecDeque queues · HashMap orders")]
    Outcome["EngineResult<br/>reports · trades · final status"]
    Replay["Replay state<br/>idempotency caches · command log"]

    Event --> Validate --> Canon --> Guard --> Match
    Match <--> Book
    Validate -->|"reject"| Outcome
    Guard -->|"reject"| Outcome
    Match --> Outcome
    Outcome --> Replay

    classDef stage fill:#2457c5,stroke:#1b3f8f,color:#ffffff;
    classDef state fill:#eaf0fb,stroke:#2457c5,color:#15202b;
    classDef io fill:#f1f3f5,stroke:#868e96,color:#15202b;
    class Validate,Canon,Guard,Match stage;
    class Book,Replay state;
    class Event,Outcome io;
```

## Runtime Flow

```mermaid
sequenceDiagram
    autonumber
    participant C as Client / UI
    participant A as Axum API
    participant R as MarketRouter
    participant E as Engine
    participant B as Book State

    C->>A: POST /events (OrderCreate)
    A->>R: process(OrderEvent)
    R->>R: dedupe by event_id
    R->>E: process_with_sequence(event, global_seq)
    Note over E: validate → canonicalize →<br/>self-trade / post-only / FOK guards
    loop taker has leaves and book crosses
        E->>B: best crossing level (price-time priority)
        B-->>E: maker order
        E->>B: update maker & taker leaves
        E->>E: emit maker-price trade + reports
    end
    Note over E: rest GTC/GTD residual,<br/>or expire IOC/MARKET residual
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
