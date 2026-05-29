# Binary Outcome Orderbook Matching Engine

A correctness-first Rust matching engine for a single YES/NO prediction market. It ingests ordered JSON create/cancel events, projects YES and NO orders onto one canonical YES-price book, matches by price-time priority at the maker's price, and returns a deterministic result per event.

See [ARCHITECTURE.md](ARCHITECTURE.md) for diagrams and invariants.

## Run

```bash
cargo test --all                       # 55 tests: unit, property, integration, contract
cargo run --bin demo-ui -- --port 3000 # optional local UI at 127.0.0.1:3000
```

## Core idea

YES and NO are the same instrument priced from opposite sides, so every order maps to one canonical YES-priced book:

| Order        | Canonical    |
| ---          | ---          |
| YES BID `p`  | bid `p`      |
| YES ASK `p`  | ask `p`      |
| NO  BID `q`  | ask `1 − q`  |
| NO  ASK `q`  | bid `1 − q`  |

Matching is then a single check: best canonical bid crosses best canonical ask. Trades execute at the resting maker's price.

## Behaviour

- LIMIT and MARKET orders; MARKET is a non-resting sweep at its defined price.
- GTC, IOC, FOK, GTD time-in-force.
- `post_only` (rejects if crossing) and per-order `max_slippage_bps` for MARKET.
- Owner-only cancel; explicit GTD expiry via `Engine::expire(now_ms)`.
- Idempotent on `event_id`; replayable command log; multi-market routing.
- `u128` wei prices/sizes, no floats; slippage math is checked.

## Design and trade-offs

- **Single-writer per market.** `Engine::process` is the only mutator, so matching is lock-free internally, deterministic, and replayable. `MarketRouter` adds one engine per market with global sequencing.
- **`BTreeMap<Price, VecDeque<OrderId>>`** for ordered levels with FIFO inside. Chosen for auditability; price space is bounded (~999 ticks), so production would profile a flat tick array or intrusive queues. The matching contract and tests would not change.
- **Maker-price execution** protects the resting order's quoted price, following standard exchange convention.
- **No floats** because rounding error in a money engine loses funds.
- **Docs over a polished binary.** Effort went into an architecture doc, invariants, and tests rather than a production binary, since the brief asked for a correct library and deployability awareness, not a running service.
- Persistence, auth, risk, and settlement are out of scope per the brief.

## Code-review flags

- In-memory caches and logs grow unbounded; production needs eviction or WAL spillover.
- The demo's `Arc<Mutex<_>>` poisons on a handler panic; fine for a demo, not for a gateway.
- Rejected orders are retained to block `order_id` reuse, at one map slot each.
- Trade IDs are per-market; cross-market consumers must key on `market_id`.
- GTD expiry is explicit, so a scheduler must drive `expire(now_ms)` in production.

## With more time (priority order)

1. Durable WAL with fsync policy, state-hash checks, snapshots, and crash-recovery tests.
2. Intrusive price-level queues with stable handles for O(1) middle cancel.
3. Cancel/replace with explicit priority-loss rules.
4. Bounded caches and additional self-trade-prevention modes.

## Scaling notes

The single-writer model shards cleanly: one engine per market, a per-shard sequencer (e.g. Kafka/Raft) for ordering, and state-hash replication across replicas. Throughput within a shard comes from the data-structure swap above and a channel-fed matcher task, not from locks inside matching.

## Tooling

CI runs fmt, clippy (`-D warnings`), tests, bench compilation, and a security audit. Dependabot tracks cargo and action updates.
