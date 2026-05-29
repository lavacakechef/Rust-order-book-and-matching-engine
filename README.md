# Binary Outcome Orderbook Matching Engine

A correctness-first Rust matching engine for a single YES/NO prediction market. It ingests ordered JSON create/cancel events, projects YES and NO orders onto one canonical YES-priced book, and matches by price-time priority at the maker's price — returning a deterministic result for every event.

Supports LIMIT and MARKET orders; GTC/IOC/FOK/GTD; post-only; per-order market slippage; owner-only cancel; idempotent replay; and multi-market routing. Prices and sizes are integer wei — no floats.

See [ARCHITECTURE.md](ARCHITECTURE.md) for diagrams, invariants, and a requirement-by-requirement coverage table.

## Run

```bash
cargo test --all                       # 55 tests: unit, property, integration, contract
cargo run --bin demo-ui -- --port 3000 # optional local UI at 127.0.0.1:3000
```

## Core idea

YES and NO are the same instrument priced from opposite sides, so every order maps onto one canonical YES-priced book:

| Order        | Canonical    |
| ---          | ---          |
| YES BID `p`  | bid `p`      |
| YES ASK `p`  | ask `p`      |
| NO  BID `q`  | ask `1 − q`  |
| NO  ASK `q`  | bid `1 − q`  |

Matching is then a single check: the best canonical bid crosses the best canonical ask. Trades print at the resting maker's price.

## Design and trade-offs

- **Single-writer per market.** `Engine::process` is the only mutator, so matching is lock-free internally, deterministic, and replayable. `MarketRouter` adds one engine per market with global sequencing.
- **`BTreeMap<Price, VecDeque<OrderId>>`** gives ordered price levels with FIFO inside. Chosen for auditability; the price space is bounded (~999 ticks), so production would profile a flat tick array or intrusive queues — without changing the matching contract or tests.
- **Maker-price execution** protects the resting order's quoted price, following standard exchange convention.
- **No floats**, because rounding error in a money engine loses funds.
- **Docs over a polished binary.** Effort went into architecture, invariants, and tests rather than a runnable service, matching the brief's ask for a correct library with deployability in mind.
- Persistence, auth, risk, and settlement are out of scope per the brief.

## Code-review flags

- In-memory caches and logs grow unbounded; production needs eviction or WAL spillover.
- The demo's mutex poisons on a handler panic — fine for a demo, not for a gateway.
- Rejected orders are retained to block `order_id` reuse, at one map slot each.
- Trade IDs are per-market; cross-market consumers must key on `market_id`.
- GTD expiry is explicit, so a scheduler must drive `expire(now_ms)` in production.

## With more time (priority order)

1. Durable WAL with fsync policy, state-hash checks, snapshots, and crash-recovery tests.
2. Intrusive price-level queues with stable handles for O(1) middle cancel.
3. Cancel/replace with explicit priority-loss rules.
4. Bounded caches and additional self-trade-prevention modes.

## Scaling

The single-writer model shards cleanly: one engine per market, a per-shard sequencer (e.g. Kafka/Raft) for ordering, and state-hash replication across replicas. Throughput within a shard comes from the data-structure swap above and a channel-fed matcher task — not from locks inside matching.

## Tooling

CI runs formatting, clippy (`-D warnings`), tests, benchmark compilation, and a security audit. Dependabot tracks cargo and action updates.
