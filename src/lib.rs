//! Binary-outcome orderbook and matching engine.
//!
//! The library implements a single-writer matching engine for a YES/NO prediction
//! market. YES and NO orders are normalised onto one canonical YES-price book; orders
//! match by strict price-time priority and execute at the resting maker's price.
//!
//! See `README.md` and `ARCHITECTURE.md` for the matching pipeline, invariants, and
//! out-of-scope items.
//!
//! # Quick start
//!
//! ```
//! use binary_outcome_orderbook::{Engine, EngineConfig, OrderEvent, ResultKind};
//!
//! let raw = r#"{
//!   "type": "order_create",
//!   "event_id": "01J9X8K2QF6N4P5V7B3R9C2D1E",
//!   "order_id": "0x9a368daa",
//!   "user_id": "0xcF63C5a7",
//!   "market_id": 1,
//!   "outcome": "YES",
//!   "side": "BID",
//!   "order_type": "LIMIT",
//!   "price": 300000000000000000,
//!   "size": 1000000000000000000,
//!   "time_in_force": "GTC"
//! }"#;
//!
//! let event: OrderEvent = serde_json::from_str(raw).unwrap();
//! let mut engine = Engine::new(EngineConfig::default());
//! let result = engine.process(event);
//! assert_eq!(result.kind, ResultKind::Rested);
//! ```

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};

pub type Price = u128;
pub type Quantity = u128;
pub type EventId = String;
pub type OrderId = String;
pub type UserId = String;

/// Wei-scale unit. Prices and sizes are integer multiples of `ONE = 1e18`.
pub const ONE: Price = 1_000_000_000_000_000_000;
/// Minimum tradeable price (`0.1¢`).
pub const MIN_PRICE: Price = ONE / 1_000;
/// Maximum tradeable price (`99.9¢`).
pub const MAX_PRICE: Price = ONE - MIN_PRICE;
/// Default `market_id` used by [`Engine::default`] and the demo UI.
pub const DEFAULT_MARKET_ID: u32 = 1;

mod serde_u128 {
    use serde::{
        Deserializer, Serializer,
        de::{Error, Visitor},
    };
    use std::fmt;

    struct U128Visitor;

    impl<'de> Visitor<'de> for U128Visitor {
        type Value = u128;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a u128 decimal string or positive integer")
        }

        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: Error,
        {
            Ok(u128::from(value))
        }

        fn visit_u128<E>(self, value: u128) -> Result<Self::Value, E>
        where
            E: Error,
        {
            Ok(value)
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: Error,
        {
            value.parse::<u128>().map_err(E::custom)
        }

        fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
        where
            E: Error,
        {
            self.visit_str(&value)
        }
    }

    pub fn serialize<S>(value: &u128, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<u128, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(U128Visitor)
    }

    pub mod option {
        use super::U128Visitor;
        use serde::{
            Deserializer, Serializer,
            de::{Error, Visitor},
        };
        use std::fmt;

        pub fn serialize<S>(value: &Option<u128>, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            match value {
                Some(value) => serializer.serialize_some(&value.to_string()),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<u128>, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct OptionalU128Visitor;

            impl<'de> Visitor<'de> for OptionalU128Visitor {
                type Value = Option<u128>;

                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("null, a u128 decimal string, or a positive integer")
                }

                fn visit_none<E>(self) -> Result<Self::Value, E>
                where
                    E: Error,
                {
                    Ok(None)
                }

                fn visit_unit<E>(self) -> Result<Self::Value, E>
                where
                    E: Error,
                {
                    Ok(None)
                }

                fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
                where
                    D: Deserializer<'de>,
                {
                    deserializer.deserialize_any(U128Visitor).map(Some)
                }
            }

            deserializer.deserialize_option(OptionalU128Visitor)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Outcome {
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Side {
    Bid,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum OrderType {
    Limit,
    Market,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TimeInForce {
    Gtc,
    Ioc,
    Fok,
    Gtd,
}

fn default_tif() -> TimeInForce {
    TimeInForce::Gtc
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookSide {
    Bid,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    New,
    PartiallyFilled,
    Filled,
    Canceled,
    Expired,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionType {
    New,
    Trade,
    Canceled,
    Expired,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Rested,
    Filled,
    PartiallyFilled,
    Canceled,
    Expired,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    EmptyEventId,
    EmptyOrderId,
    EmptyUserId,
    UnknownMarket,
    InvalidPrice,
    InvalidSize,
    InvalidSlippage,
    InvalidTimeInForce,
    InvalidPostOnly,
    DuplicateEventConflict,
    DuplicateOrderId,
    PostOnlyWouldCross,
    FokNotFillable,
    SelfTradePrevented,
    WrongUser,
    UnknownOrder,
    TerminalOrder,
    NoLiquidity,
    Overflow,
}

/// Order-stream input. The engine consumes these in arrival order and produces one
/// [`EngineResult`] per event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrderEvent {
    OrderCreate(OrderCreate),
    OrderCancel(OrderCancel),
}

impl OrderEvent {
    pub fn event_id(&self) -> &str {
        match self {
            Self::OrderCreate(event) => &event.event_id,
            Self::OrderCancel(event) => &event.event_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command_type", rename_all = "snake_case")]
pub enum EngineCommand {
    OrderEvent { event: OrderEvent },
    Expire { command: ExpireCommand },
}

impl EngineCommand {
    pub fn command_id(&self) -> &str {
        match self {
            Self::OrderEvent { event } => event.event_id(),
            Self::Expire { command } => &command.event_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpireCommand {
    pub event_id: EventId,
    pub market_id: Option<u32>,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderCreate {
    pub event_id: EventId,
    pub order_id: OrderId,
    pub user_id: UserId,
    pub market_id: u32,
    pub outcome: Outcome,
    pub side: Side,
    pub order_type: OrderType,
    #[serde(with = "serde_u128")]
    pub price: Price,
    #[serde(with = "serde_u128")]
    pub size: Quantity,
    #[serde(default = "default_tif")]
    pub time_in_force: TimeInForce,
    #[serde(default)]
    pub post_only: bool,
    #[serde(default)]
    pub max_slippage_bps: u32,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderCancel {
    pub event_id: EventId,
    pub order_id: OrderId,
    pub user_id: UserId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineConfig {
    pub market_id: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            market_id: DEFAULT_MARKET_ID,
        }
    }
}

/// Result of processing a single [`OrderEvent`] or expiry command.
///
/// `kind` summarises the outcome for routing/observability; `status` is the order's
/// terminal status for this event; `reports` is the FIX-style execution report
/// stream (one per side per fill plus a terminal report); `trades` is the list of
/// matches produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineResult {
    pub event_id: EventId,
    pub sequence: u64,
    pub kind: ResultKind,
    pub order_id: Option<OrderId>,
    pub status: Option<OrderStatus>,
    pub reason: Option<RejectReason>,
    pub reports: Vec<ExecutionReport>,
    pub trades: Vec<Trade>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub sequence: u64,
    pub order_id: OrderId,
    pub user_id: UserId,
    pub exec_type: ExecutionType,
    pub status: OrderStatus,
    pub reason: Option<RejectReason>,
    #[serde(with = "serde_u128")]
    pub filled_size: Quantity,
    #[serde(with = "serde_u128")]
    pub leaves_size: Quantity,
    #[serde(with = "serde_u128::option")]
    pub display_price: Option<Price>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trade {
    pub trade_id: u64,
    pub sequence: u64,
    pub taker_order_id: OrderId,
    pub maker_order_id: OrderId,
    pub taker_user_id: UserId,
    pub maker_user_id: UserId,
    pub taker_outcome: Outcome,
    pub maker_outcome: Outcome,
    pub taker_side: Side,
    pub maker_side: Side,
    #[serde(with = "serde_u128")]
    pub yes_price: Price,
    #[serde(with = "serde_u128")]
    pub taker_display_price: Price,
    #[serde(with = "serde_u128")]
    pub maker_display_price: Price,
    #[serde(with = "serde_u128")]
    pub size: Quantity,
    #[serde(with = "serde_u128")]
    pub taker_remaining: Quantity,
    #[serde(with = "serde_u128")]
    pub maker_remaining: Quantity,
    pub taker_status: OrderStatus,
    pub maker_status: OrderStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookSnapshot {
    pub sequence: u64,
    pub depth: usize,
    pub canonical_bids: Vec<PriceLevel>,
    pub canonical_asks: Vec<PriceLevel>,
    pub yes_bids: Vec<PriceLevel>,
    pub yes_asks: Vec<PriceLevel>,
    pub no_bids: Vec<PriceLevel>,
    pub no_asks: Vec<PriceLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceLevel {
    #[serde(with = "serde_u128")]
    pub price: Price,
    #[serde(with = "serde_u128")]
    pub total_size: Quantity,
    pub orders: Vec<OrderLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderLevel {
    pub order_id: OrderId,
    pub user_id: UserId,
    #[serde(with = "serde_u128")]
    pub remaining: Quantity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayReport {
    pub results: Vec<EngineResult>,
    pub snapshot: BookSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterReplayReport {
    pub results: Vec<EngineResult>,
    pub snapshots: Vec<RouterSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterSnapshot {
    pub market_id: u32,
    pub snapshot: BookSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRecord {
    pub order_id: OrderId,
    pub user_id: UserId,
    pub market_id: u32,
    pub outcome: Outcome,
    pub side: Side,
    pub order_type: OrderType,
    #[serde(with = "serde_u128")]
    pub original_price: Price,
    #[serde(with = "serde_u128")]
    pub canonical_price: Price,
    pub canonical_side: BookSide,
    #[serde(with = "serde_u128")]
    pub original_size: Quantity,
    #[serde(with = "serde_u128")]
    pub remaining: Quantity,
    pub created_sequence: u64,
    pub status: OrderStatus,
    pub time_in_force: TimeInForce,
    pub expires_at_ms: Option<u64>,
    pub post_only: bool,
}

impl OrderRecord {
    fn from_create(create: &OrderCreate, canonical: CanonicalOrder, sequence: u64) -> Self {
        Self {
            order_id: create.order_id.clone(),
            user_id: create.user_id.clone(),
            market_id: create.market_id,
            outcome: create.outcome,
            side: create.side,
            order_type: create.order_type,
            original_price: create.price,
            canonical_price: canonical.price,
            canonical_side: canonical.side,
            original_size: create.size,
            remaining: create.size,
            created_sequence: sequence,
            status: OrderStatus::New,
            time_in_force: create.time_in_force,
            expires_at_ms: create.expires_at_ms,
            post_only: create.post_only,
        }
    }

    pub fn display_price_for_yes(&self, yes_price: Price) -> Price {
        match self.outcome {
            Outcome::Yes => yes_price,
            Outcome::No => ONE - yes_price,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CanonicalOrder {
    side: BookSide,
    price: Price,
}

#[derive(Debug, Clone, Copy)]
struct ReportInput {
    exec_type: ExecutionType,
    status: OrderStatus,
    reason: Option<RejectReason>,
    filled_size: Quantity,
    leaves_size: Quantity,
    display_price: Option<Price>,
}

#[derive(Debug, Clone)]
struct CachedResult {
    event: OrderEvent,
    result: EngineResult,
}

#[derive(Debug, Clone)]
struct CachedExpireResults {
    command: ExpireCommand,
    results: Vec<EngineResult>,
}

/// Single-writer matching engine for one binary-outcome market.
///
/// The engine is mutated only via [`Engine::process`] (or [`Engine::expire`]) and
/// holds no internal concurrency. Pair with an external lock or single-threaded
/// dispatcher when sharing across tasks.
#[derive(Debug, Default)]
pub struct Engine {
    config: EngineConfig,
    sequence: u64,
    next_trade_id: u64,
    bids: BTreeMap<Price, VecDeque<OrderId>>,
    asks: BTreeMap<Price, VecDeque<OrderId>>,
    orders: HashMap<OrderId, OrderRecord>,
    event_cache: HashMap<EventId, CachedResult>,
    expire_cache: HashMap<EventId, CachedExpireResults>,
    event_log: Vec<OrderEvent>,
    command_log: Vec<EngineCommand>,
    trades: Vec<Trade>,
    reports: Vec<ExecutionReport>,
}

/// Multi-market wrapper that owns one [`Engine`] per `market_id`.
///
/// The router assigns a global monotonic sequence across all markets, enforces
/// globally unique `order_id`s, and is the canonical replay source for routed
/// systems via [`MarketRouter::command_log`].
#[derive(Debug, Default)]
pub struct MarketRouter {
    sequence: u64,
    engines: HashMap<u32, Engine>,
    order_market: HashMap<OrderId, u32>,
    event_cache: HashMap<EventId, CachedResult>,
    expire_cache: HashMap<EventId, CachedExpireResults>,
    command_log: Vec<EngineCommand>,
}

impl MarketRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_market_ids(market_ids: impl IntoIterator<Item = u32>) -> Self {
        let mut router = Self::new();
        for market_id in market_ids {
            router.ensure_market(market_id);
        }
        router
    }

    pub fn process(&mut self, event: OrderEvent) -> EngineResult {
        let command = EngineCommand::OrderEvent {
            event: event.clone(),
        };
        let event_id = event.event_id().to_owned();
        if !event_id.is_empty() {
            if let Some(cached) = self.event_cache.get(&event_id) {
                if cached.event == event {
                    return cached.result.clone();
                }
                return self.reject_at(
                    event_id,
                    None,
                    RejectReason::DuplicateEventConflict,
                    self.sequence,
                );
            }
        }

        self.sequence += 1;
        let sequence = self.sequence;
        let result = match &event {
            OrderEvent::OrderCreate(create) => self.process_create(event.clone(), create, sequence),
            OrderEvent::OrderCancel(cancel) => self.process_cancel(cancel, sequence),
        };

        if !event_id.is_empty() {
            self.event_cache.insert(
                event_id,
                CachedResult {
                    event,
                    result: result.clone(),
                },
            );
        }
        self.command_log.push(command);
        result
    }

    pub fn expire(&mut self, market_id: u32, now_ms: u64) -> Vec<EngineResult> {
        let command = ExpireCommand {
            event_id: format!("expire:{market_id}:{now_ms}"),
            market_id: Some(market_id),
            now_ms,
        };
        self.process_expire_command(command)
    }

    pub fn expire_all(&mut self, now_ms: u64) -> Vec<EngineResult> {
        let command = ExpireCommand {
            event_id: format!("expire:all:{now_ms}"),
            market_id: None,
            now_ms,
        };
        self.process_expire_command(command)
    }

    pub fn process_command(&mut self, command: EngineCommand) -> Vec<EngineResult> {
        match command {
            EngineCommand::OrderEvent { event } => vec![self.process(event)],
            EngineCommand::Expire { command } => self.process_expire_command(command),
        }
    }

    fn process_expire_command(&mut self, command: ExpireCommand) -> Vec<EngineResult> {
        if !command.event_id.is_empty() {
            if let Some(cached) = self.expire_cache.get(&command.event_id) {
                if cached.command == command {
                    return cached.results.clone();
                }
                return vec![self.reject_at(
                    command.event_id,
                    None,
                    RejectReason::DuplicateEventConflict,
                    self.sequence,
                )];
            }
        }

        let results = match command.market_id {
            Some(market_id) => self
                .engines
                .get_mut(&market_id)
                .map(|engine| {
                    engine.expire_with_sequence_source(command.clone(), Some(&mut self.sequence))
                })
                .unwrap_or_default(),
            None => self.expire_all_with_command(command.clone()),
        };

        if !command.event_id.is_empty() {
            self.expire_cache.insert(
                command.event_id.clone(),
                CachedExpireResults {
                    command: command.clone(),
                    results: results.clone(),
                },
            );
        }
        self.command_log.push(EngineCommand::Expire { command });
        results
    }

    fn expire_all_with_command(&mut self, command: ExpireCommand) -> Vec<EngineResult> {
        let mut market_ids = self.market_ids();
        market_ids.sort_unstable();
        let mut results = Vec::new();
        for market_id in market_ids {
            let market_command = ExpireCommand {
                event_id: format!("{}:{market_id}", command.event_id),
                market_id: Some(market_id),
                now_ms: command.now_ms,
            };
            if let Some(engine) = self.engines.get_mut(&market_id) {
                results.extend(
                    engine.expire_with_sequence_source(market_command, Some(&mut self.sequence)),
                );
            }
        }
        results
    }

    pub fn snapshot(&self, market_id: u32, depth: usize) -> Option<BookSnapshot> {
        self.engines
            .get(&market_id)
            .map(|engine| engine.snapshot(depth))
    }

    pub fn snapshots(&self, depth: usize) -> Vec<RouterSnapshot> {
        let mut market_ids = self.market_ids();
        market_ids.sort_unstable();
        market_ids
            .into_iter()
            .filter_map(|market_id| {
                self.snapshot(market_id, depth)
                    .map(|snapshot| RouterSnapshot {
                        market_id,
                        snapshot,
                    })
            })
            .collect()
    }

    pub fn trades(&self, market_id: u32) -> Option<&[Trade]> {
        self.engines.get(&market_id).map(Engine::trades)
    }

    pub fn market_ids(&self) -> Vec<u32> {
        self.engines.keys().copied().collect()
    }

    pub fn order_market(&self, order_id: &str) -> Option<u32> {
        self.order_market.get(order_id).copied()
    }

    pub fn command_log(&self) -> &[EngineCommand] {
        &self.command_log
    }

    pub fn replay_commands(commands: &[EngineCommand]) -> RouterReplayReport {
        let mut router = Self::new();
        let mut results = Vec::new();
        for command in commands {
            results.extend(router.process_command(command.clone()));
        }
        let snapshots = router.snapshots(20);
        RouterReplayReport { results, snapshots }
    }

    fn process_create(
        &mut self,
        event: OrderEvent,
        create: &OrderCreate,
        sequence: u64,
    ) -> EngineResult {
        if self.order_market.contains_key(&create.order_id) {
            return self.reject_at(
                create.event_id.clone(),
                Some(create.order_id.clone()),
                RejectReason::DuplicateOrderId,
                sequence,
            );
        }

        let engine = self.ensure_market(create.market_id);
        let result = engine.process_with_sequence(event, sequence);
        if engine.order(&create.order_id).is_some() {
            self.order_market
                .insert(create.order_id.clone(), create.market_id);
        }
        result
    }

    fn process_cancel(&mut self, cancel: &OrderCancel, sequence: u64) -> EngineResult {
        if let Some(reason) = validate_cancel_fields(cancel) {
            return self.reject_at(
                cancel.event_id.clone(),
                cancel_reject_order_id(cancel),
                reason,
                sequence,
            );
        }

        let Some(market_id) = self.order_market.get(&cancel.order_id).copied() else {
            return self.reject_at(
                cancel.event_id.clone(),
                cancel_reject_order_id(cancel),
                RejectReason::UnknownOrder,
                sequence,
            );
        };

        self.engines
            .get_mut(&market_id)
            .expect("indexed market exists")
            .process_with_sequence(OrderEvent::OrderCancel(cancel.clone()), sequence)
    }

    fn ensure_market(&mut self, market_id: u32) -> &mut Engine {
        self.engines
            .entry(market_id)
            .or_insert_with(|| Engine::new(EngineConfig { market_id }))
    }

    fn reject_at(
        &self,
        event_id: EventId,
        order_id: Option<OrderId>,
        reason: RejectReason,
        sequence: u64,
    ) -> EngineResult {
        EngineResult {
            event_id,
            sequence,
            kind: ResultKind::Rejected,
            order_id,
            status: Some(OrderStatus::Rejected),
            reason: Some(reason),
            reports: Vec::new(),
            trades: Vec::new(),
        }
    }
}

impl Engine {
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config,
            sequence: 0,
            next_trade_id: 0,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            orders: HashMap::new(),
            event_cache: HashMap::new(),
            expire_cache: HashMap::new(),
            event_log: Vec::new(),
            command_log: Vec::new(),
            trades: Vec::new(),
            reports: Vec::new(),
        }
    }

    /// Process one order event and return its result.
    ///
    /// Replaying an `event_id` with the same payload returns the cached result and
    /// does not mutate state; replaying with a different payload returns a
    /// [`RejectReason::DuplicateEventConflict`] reject.
    pub fn process(&mut self, event: OrderEvent) -> EngineResult {
        self.process_with_optional_sequence(event, None)
    }

    fn process_with_sequence(&mut self, event: OrderEvent, sequence: u64) -> EngineResult {
        self.process_with_optional_sequence(event, Some(sequence))
    }

    fn process_with_optional_sequence(
        &mut self,
        event: OrderEvent,
        sequence: Option<u64>,
    ) -> EngineResult {
        let event_id = event.event_id().to_owned();
        if !event_id.is_empty() {
            if let Some(cached) = self.event_cache.get(&event_id) {
                if cached.event == event {
                    return cached.result.clone();
                }
                return EngineResult {
                    event_id,
                    sequence: self.sequence,
                    kind: ResultKind::Rejected,
                    order_id: None,
                    status: Some(OrderStatus::Rejected),
                    reason: Some(RejectReason::DuplicateEventConflict),
                    reports: Vec::new(),
                    trades: Vec::new(),
                };
            }
        }

        match sequence {
            Some(sequence) => self.sequence = sequence,
            None => self.sequence += 1,
        }
        let result = match &event {
            OrderEvent::OrderCreate(create) => self.process_create(create),
            OrderEvent::OrderCancel(cancel) => self.process_cancel(cancel),
        };

        if !event_id.is_empty() {
            self.event_cache.insert(
                event_id,
                CachedResult {
                    event: event.clone(),
                    result: result.clone(),
                },
            );
        }
        self.command_log.push(EngineCommand::OrderEvent {
            event: event.clone(),
        });
        self.event_log.push(event);
        result
    }

    /// Expire all GTD orders with `expires_at_ms <= now_ms` and return one result
    /// per expired order. Idempotent on `(market_id, now_ms)`.
    pub fn expire(&mut self, now_ms: u64) -> Vec<EngineResult> {
        let command = ExpireCommand {
            event_id: format!("expire:{}:{now_ms}", self.config.market_id),
            market_id: Some(self.config.market_id),
            now_ms,
        };
        self.expire_with_command(command)
    }

    fn expire_with_command(&mut self, command: ExpireCommand) -> Vec<EngineResult> {
        if !command.event_id.is_empty() {
            if let Some(cached) = self.expire_cache.get(&command.event_id) {
                if cached.command == command {
                    return cached.results.clone();
                }
                return vec![EngineResult {
                    event_id: command.event_id,
                    sequence: self.sequence,
                    kind: ResultKind::Rejected,
                    order_id: None,
                    status: Some(OrderStatus::Rejected),
                    reason: Some(RejectReason::DuplicateEventConflict),
                    reports: Vec::new(),
                    trades: Vec::new(),
                }];
            }
        }

        let results = self.expire_with_sequence_source(command.clone(), None);
        if !command.event_id.is_empty() {
            self.expire_cache.insert(
                command.event_id.clone(),
                CachedExpireResults {
                    command: command.clone(),
                    results: results.clone(),
                },
            );
        }
        self.command_log.push(EngineCommand::Expire { command });
        results
    }

    // When `global_sequence` is Some this path is being driven by `MarketRouter`,
    // which owns the canonical command log and idempotency caches. The per-engine
    // `command_log` is intentionally not updated in that case to keep replay
    // sourced from a single log; replay through `Engine::replay_commands` is only
    // supported when the engine is used standalone.
    fn expire_with_sequence_source(
        &mut self,
        command: ExpireCommand,
        mut global_sequence: Option<&mut u64>,
    ) -> Vec<EngineResult> {
        let expired_ids: Vec<OrderId> = self
            .orders
            .values()
            .filter(|order| {
                order.status == OrderStatus::New || order.status == OrderStatus::PartiallyFilled
            })
            .filter(|order| order.time_in_force == TimeInForce::Gtd)
            .filter(|order| {
                order
                    .expires_at_ms
                    .is_some_and(|deadline| deadline <= command.now_ms)
            })
            .map(|order| order.order_id.clone())
            .collect();

        let mut results = Vec::with_capacity(expired_ids.len());
        for order_id in expired_ids {
            let sequence = match global_sequence.as_mut() {
                Some(sequence) => {
                    **sequence += 1;
                    **sequence
                }
                None => {
                    self.sequence += 1;
                    self.sequence
                }
            };
            self.sequence = sequence;
            let report = self.expire_order(order_id.clone(), None);
            results.push(EngineResult {
                event_id: format!("{}:{order_id}", command.event_id),
                sequence,
                kind: ResultKind::Expired,
                order_id: Some(order_id),
                status: Some(OrderStatus::Expired),
                reason: None,
                reports: vec![report],
                trades: Vec::new(),
            });
        }
        results
    }

    pub fn snapshot(&self, depth: usize) -> BookSnapshot {
        BookSnapshot {
            sequence: self.sequence,
            depth,
            canonical_bids: self.snapshot_side(BookSide::Bid, depth, true),
            canonical_asks: self.snapshot_side(BookSide::Ask, depth, false),
            yes_bids: self.snapshot_logical(Outcome::Yes, Side::Bid, depth),
            yes_asks: self.snapshot_logical(Outcome::Yes, Side::Ask, depth),
            no_bids: self.snapshot_logical(Outcome::No, Side::Bid, depth),
            no_asks: self.snapshot_logical(Outcome::No, Side::Ask, depth),
        }
    }

    pub fn replay(events: &[OrderEvent]) -> ReplayReport {
        let mut engine = Self::new(EngineConfig::default());
        let results = events
            .iter()
            .cloned()
            .map(|event| engine.process(event))
            .collect::<Vec<_>>();
        let snapshot = engine.snapshot(20);
        ReplayReport { results, snapshot }
    }

    pub fn process_command(&mut self, command: EngineCommand) -> Vec<EngineResult> {
        match command {
            EngineCommand::OrderEvent { event } => vec![self.process(event)],
            EngineCommand::Expire { command } => self.expire_with_command(command),
        }
    }

    pub fn replay_commands(commands: &[EngineCommand]) -> ReplayReport {
        let mut engine = Self::new(EngineConfig::default());
        let mut results = Vec::new();
        for command in commands {
            results.extend(engine.process_command(command.clone()));
        }
        let snapshot = engine.snapshot(20);
        ReplayReport { results, snapshot }
    }

    pub fn trades(&self) -> &[Trade] {
        &self.trades
    }

    pub fn reports(&self) -> &[ExecutionReport] {
        &self.reports
    }

    pub fn event_log(&self) -> &[OrderEvent] {
        &self.event_log
    }

    pub fn command_log(&self) -> &[EngineCommand] {
        &self.command_log
    }

    pub fn order(&self, order_id: &str) -> Option<&OrderRecord> {
        self.orders.get(order_id)
    }

    fn process_create(&mut self, create: &OrderCreate) -> EngineResult {
        let mut reports = Vec::new();
        let mut trades = Vec::new();

        if let Some(reason) = self.validate_create(create) {
            let report = self.rejected_report_for_create(create, reason);
            reports.push(report.clone());
            self.reports.push(report);
            return EngineResult {
                event_id: create.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Rejected,
                order_id: Some(create.order_id.clone()).filter(|id| !id.is_empty()),
                status: Some(OrderStatus::Rejected),
                reason: Some(reason),
                reports,
                trades,
            };
        }

        let canonical = canonicalize(create.outcome, create.side, create.price);
        let effective = if create.order_type == OrderType::Market {
            effective_limit(canonical, create.max_slippage_bps)
        } else {
            Some(canonical)
        };
        let limit = match effective {
            Some(limit) => limit,
            None => {
                let report = self.rejected_report_for_create(create, RejectReason::Overflow);
                reports.push(report.clone());
                self.reports.push(report);
                return EngineResult {
                    event_id: create.event_id.clone(),
                    sequence: self.sequence,
                    kind: ResultKind::Rejected,
                    order_id: Some(create.order_id.clone()),
                    status: Some(OrderStatus::Rejected),
                    reason: Some(RejectReason::Overflow),
                    reports,
                    trades,
                };
            }
        };

        debug_assert_eq!(
            canonical.side, limit.side,
            "effective_limit must preserve canonical side"
        );
        let mut taker = OrderRecord::from_create(create, limit, self.sequence);

        if self.would_self_trade(&taker) {
            // Rejected creates are persisted with their terminal status so the
            // same `order_id` cannot be reused; a subsequent create with this id
            // surfaces `DuplicateOrderId` instead of silently creating a second
            // order under the same handle.
            taker.status = OrderStatus::Rejected;
            self.orders.insert(taker.order_id.clone(), taker.clone());
            let report = self.report_for_order(
                &taker,
                ReportInput {
                    exec_type: ExecutionType::Rejected,
                    status: OrderStatus::Rejected,
                    reason: Some(RejectReason::SelfTradePrevented),
                    filled_size: 0,
                    leaves_size: taker.remaining,
                    display_price: Some(taker.original_price),
                },
            );
            reports.push(report.clone());
            self.reports.push(report);
            return EngineResult {
                event_id: create.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Rejected,
                order_id: Some(create.order_id.clone()),
                status: Some(OrderStatus::Rejected),
                reason: Some(RejectReason::SelfTradePrevented),
                reports,
                trades,
            };
        }

        if create.post_only {
            if create.order_type != OrderType::Limit
                || matches!(create.time_in_force, TimeInForce::Ioc | TimeInForce::Fok)
            {
                return self.reject_create_with_record(
                    create,
                    taker,
                    RejectReason::InvalidPostOnly,
                    &mut reports,
                    trades,
                );
            }
            if self.would_cross(&taker) {
                return self.reject_create_with_record(
                    create,
                    taker,
                    RejectReason::PostOnlyWouldCross,
                    &mut reports,
                    trades,
                );
            }
        }

        if create.time_in_force == TimeInForce::Fok && !self.can_fully_fill(&taker) {
            return self.reject_create_with_record(
                create,
                taker,
                RejectReason::FokNotFillable,
                &mut reports,
                trades,
            );
        }

        let original_size = taker.remaining;
        while taker.remaining > 0 {
            let Some((maker_price, maker_id)) =
                self.best_crossing_order(taker.canonical_side, taker.canonical_price)
            else {
                break;
            };
            let maker_snapshot = self.orders.get(&maker_id).cloned().expect("maker exists");
            let fill_size = taker.remaining.min(maker_snapshot.remaining);
            taker.remaining -= fill_size;
            let taker_status = if taker.remaining == 0 {
                OrderStatus::Filled
            } else {
                OrderStatus::PartiallyFilled
            };
            let maker_remaining = maker_snapshot.remaining - fill_size;
            let maker_status = if maker_remaining == 0 {
                OrderStatus::Filled
            } else {
                OrderStatus::PartiallyFilled
            };

            if let Some(maker) = self.orders.get_mut(&maker_id) {
                maker.remaining = maker_remaining;
                maker.status = maker_status;
            }
            if maker_remaining == 0 {
                self.pop_best(taker.canonical_side, maker_price, &maker_id);
            }

            let yes_price = maker_snapshot.canonical_price;
            self.next_trade_id += 1;
            let trade = Trade {
                trade_id: self.next_trade_id,
                sequence: self.sequence,
                taker_order_id: taker.order_id.clone(),
                maker_order_id: maker_snapshot.order_id.clone(),
                taker_user_id: taker.user_id.clone(),
                maker_user_id: maker_snapshot.user_id.clone(),
                taker_outcome: taker.outcome,
                maker_outcome: maker_snapshot.outcome,
                taker_side: taker.side,
                maker_side: maker_snapshot.side,
                yes_price,
                taker_display_price: taker.display_price_for_yes(yes_price),
                maker_display_price: maker_snapshot.display_price_for_yes(yes_price),
                size: fill_size,
                taker_remaining: taker.remaining,
                maker_remaining,
                taker_status,
                maker_status,
            };
            let maker_report = self.report_for_order(
                &maker_snapshot,
                ReportInput {
                    exec_type: ExecutionType::Trade,
                    status: maker_status,
                    reason: None,
                    filled_size: fill_size,
                    leaves_size: maker_remaining,
                    display_price: Some(maker_snapshot.display_price_for_yes(yes_price)),
                },
            );
            let taker_report = self.report_for_order(
                &taker,
                ReportInput {
                    exec_type: ExecutionType::Trade,
                    status: taker_status,
                    reason: None,
                    filled_size: fill_size,
                    leaves_size: taker.remaining,
                    display_price: Some(taker.display_price_for_yes(yes_price)),
                },
            );
            self.trades.push(trade.clone());
            self.reports.push(maker_report.clone());
            self.reports.push(taker_report.clone());
            trades.push(trade);
            reports.push(maker_report);
            reports.push(taker_report);
        }

        let filled = original_size - taker.remaining;
        if taker.remaining == 0 {
            taker.status = OrderStatus::Filled;
            self.orders.insert(taker.order_id.clone(), taker.clone());
            return EngineResult {
                event_id: create.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Filled,
                order_id: Some(create.order_id.clone()),
                status: Some(OrderStatus::Filled),
                reason: None,
                reports,
                trades,
            };
        }

        if create.order_type == OrderType::Market || create.time_in_force == TimeInForce::Ioc {
            let status = if filled == 0 {
                OrderStatus::Rejected
            } else {
                OrderStatus::Expired
            };
            let reason = if filled == 0 {
                Some(RejectReason::NoLiquidity)
            } else {
                None
            };
            taker.status = status;
            taker.remaining = 0;
            self.orders.insert(taker.order_id.clone(), taker.clone());
            let report = self.report_for_order(
                &taker,
                ReportInput {
                    exec_type: if status == OrderStatus::Rejected {
                        ExecutionType::Rejected
                    } else {
                        ExecutionType::Expired
                    },
                    status,
                    reason,
                    filled_size: 0,
                    leaves_size: 0,
                    display_price: Some(taker.original_price),
                },
            );
            reports.push(report.clone());
            self.reports.push(report);
            return EngineResult {
                event_id: create.event_id.clone(),
                sequence: self.sequence,
                kind: if status == OrderStatus::Rejected {
                    ResultKind::Rejected
                } else {
                    ResultKind::Expired
                },
                order_id: Some(create.order_id.clone()),
                status: Some(status),
                reason,
                reports,
                trades,
            };
        }

        taker.status = if filled > 0 {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::New
        };
        let report = self.report_for_order(
            &taker,
            ReportInput {
                exec_type: ExecutionType::New,
                status: taker.status,
                reason: None,
                filled_size: 0,
                leaves_size: taker.remaining,
                display_price: Some(taker.original_price),
            },
        );
        self.insert_resting_order(taker.clone());
        reports.push(report.clone());
        self.reports.push(report);
        EngineResult {
            event_id: create.event_id.clone(),
            sequence: self.sequence,
            kind: if filled > 0 {
                ResultKind::PartiallyFilled
            } else {
                ResultKind::Rested
            },
            order_id: Some(create.order_id.clone()),
            status: Some(taker.status),
            reason: None,
            reports,
            trades,
        }
    }

    fn process_cancel(&mut self, cancel: &OrderCancel) -> EngineResult {
        if let Some(reason) = validate_cancel_fields(cancel) {
            return EngineResult {
                event_id: cancel.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Rejected,
                order_id: cancel_reject_order_id(cancel),
                status: Some(OrderStatus::Rejected),
                reason: Some(reason),
                reports: Vec::new(),
                trades: Vec::new(),
            };
        }

        let Some(order) = self.orders.get(&cancel.order_id).cloned() else {
            return EngineResult {
                event_id: cancel.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Rejected,
                order_id: Some(cancel.order_id.clone()),
                status: Some(OrderStatus::Rejected),
                reason: Some(RejectReason::UnknownOrder),
                reports: Vec::new(),
                trades: Vec::new(),
            };
        };

        if order.user_id != cancel.user_id {
            return EngineResult {
                event_id: cancel.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Rejected,
                order_id: Some(cancel.order_id.clone()),
                status: Some(order.status),
                reason: Some(RejectReason::WrongUser),
                reports: Vec::new(),
                trades: Vec::new(),
            };
        }

        if !matches!(
            order.status,
            OrderStatus::New | OrderStatus::PartiallyFilled
        ) {
            return EngineResult {
                event_id: cancel.event_id.clone(),
                sequence: self.sequence,
                kind: ResultKind::Rejected,
                order_id: Some(cancel.order_id.clone()),
                status: Some(order.status),
                reason: Some(RejectReason::TerminalOrder),
                reports: Vec::new(),
                trades: Vec::new(),
            };
        }

        let report = self.cancel_order(cancel.order_id.clone(), None);
        EngineResult {
            event_id: cancel.event_id.clone(),
            sequence: self.sequence,
            kind: ResultKind::Canceled,
            order_id: Some(cancel.order_id.clone()),
            status: Some(OrderStatus::Canceled),
            reason: None,
            reports: vec![report],
            trades: Vec::new(),
        }
    }

    fn reject_create_with_record(
        &mut self,
        create: &OrderCreate,
        mut taker: OrderRecord,
        reason: RejectReason,
        reports: &mut Vec<ExecutionReport>,
        trades: Vec<Trade>,
    ) -> EngineResult {
        taker.status = OrderStatus::Rejected;
        self.orders.insert(taker.order_id.clone(), taker.clone());
        let report = self.report_for_order(
            &taker,
            ReportInput {
                exec_type: ExecutionType::Rejected,
                status: OrderStatus::Rejected,
                reason: Some(reason),
                filled_size: 0,
                leaves_size: taker.remaining,
                display_price: Some(taker.original_price),
            },
        );
        reports.push(report.clone());
        self.reports.push(report);
        EngineResult {
            event_id: create.event_id.clone(),
            sequence: self.sequence,
            kind: ResultKind::Rejected,
            order_id: Some(create.order_id.clone()),
            status: Some(OrderStatus::Rejected),
            reason: Some(reason),
            reports: reports.clone(),
            trades,
        }
    }

    fn validate_create(&self, create: &OrderCreate) -> Option<RejectReason> {
        if create.event_id.is_empty() {
            return Some(RejectReason::EmptyEventId);
        }
        if create.order_id.is_empty() {
            return Some(RejectReason::EmptyOrderId);
        }
        if create.user_id.is_empty() {
            return Some(RejectReason::EmptyUserId);
        }
        if create.market_id != self.config.market_id {
            return Some(RejectReason::UnknownMarket);
        }
        if !(MIN_PRICE..=MAX_PRICE).contains(&create.price) {
            return Some(RejectReason::InvalidPrice);
        }
        if create.size == 0 {
            return Some(RejectReason::InvalidSize);
        }
        if create.time_in_force == TimeInForce::Gtd && create.expires_at_ms.is_none() {
            return Some(RejectReason::InvalidTimeInForce);
        }
        if create.max_slippage_bps > 10_000 {
            return Some(RejectReason::InvalidSlippage);
        }
        if self.orders.contains_key(&create.order_id) {
            return Some(RejectReason::DuplicateOrderId);
        }
        None
    }

    fn rejected_report_for_create(
        &self,
        create: &OrderCreate,
        reason: RejectReason,
    ) -> ExecutionReport {
        ExecutionReport {
            sequence: self.sequence,
            order_id: create.order_id.clone(),
            user_id: create.user_id.clone(),
            exec_type: ExecutionType::Rejected,
            status: OrderStatus::Rejected,
            reason: Some(reason),
            filled_size: 0,
            leaves_size: create.size,
            display_price: Some(create.price),
        }
    }

    fn report_for_order(&self, order: &OrderRecord, input: ReportInput) -> ExecutionReport {
        ExecutionReport {
            sequence: self.sequence,
            order_id: order.order_id.clone(),
            user_id: order.user_id.clone(),
            exec_type: input.exec_type,
            status: input.status,
            reason: input.reason,
            filled_size: input.filled_size,
            leaves_size: input.leaves_size,
            display_price: input.display_price,
        }
    }

    fn insert_resting_order(&mut self, order: OrderRecord) {
        let price = order.canonical_price;
        let id = order.order_id.clone();
        match order.canonical_side {
            BookSide::Bid => self.bids.entry(price).or_default().push_back(id.clone()),
            BookSide::Ask => self.asks.entry(price).or_default().push_back(id.clone()),
        }
        self.orders.insert(id, order);
    }

    fn cancel_order(&mut self, order_id: OrderId, reason: Option<RejectReason>) -> ExecutionReport {
        let mut order = self.orders.get(&order_id).cloned().expect("order exists");
        order.status = OrderStatus::Canceled;
        order.remaining = 0;
        let report = self.report_for_order(
            &order,
            ReportInput {
                exec_type: ExecutionType::Canceled,
                status: OrderStatus::Canceled,
                reason,
                filled_size: 0,
                leaves_size: 0,
                display_price: Some(order.original_price),
            },
        );
        self.remove_order_from_book(order.canonical_side, order.canonical_price, &order_id);
        self.orders.insert(order_id, order);
        self.reports.push(report.clone());
        report
    }

    fn expire_order(&mut self, order_id: OrderId, reason: Option<RejectReason>) -> ExecutionReport {
        let mut order = self.orders.get(&order_id).cloned().expect("order exists");
        order.status = OrderStatus::Expired;
        order.remaining = 0;
        let report = self.report_for_order(
            &order,
            ReportInput {
                exec_type: ExecutionType::Expired,
                status: OrderStatus::Expired,
                reason,
                filled_size: 0,
                leaves_size: 0,
                display_price: Some(order.original_price),
            },
        );
        self.remove_order_from_book(order.canonical_side, order.canonical_price, &order_id);
        self.orders.insert(order_id, order);
        self.reports.push(report.clone());
        report
    }

    fn would_self_trade(&self, taker: &OrderRecord) -> bool {
        self.any_active_crossing_order(taker.canonical_side, taker.canonical_price, |maker| {
            maker.user_id == taker.user_id
        })
    }

    fn would_cross(&self, taker: &OrderRecord) -> bool {
        self.any_active_crossing_order(taker.canonical_side, taker.canonical_price, |_| true)
    }

    fn can_fully_fill(&self, taker: &OrderRecord) -> bool {
        let mut accumulated: Quantity = 0;
        match taker.canonical_side {
            BookSide::Bid => {
                for (_price, queue) in self.asks.range(..=taker.canonical_price) {
                    for id in queue {
                        let Some(order) = self.orders.get(id).filter(|order| is_active(order))
                        else {
                            continue;
                        };
                        let Some(next) = accumulated.checked_add(order.remaining) else {
                            return true;
                        };
                        accumulated = next;
                        if accumulated >= taker.remaining {
                            return true;
                        }
                    }
                }
            }
            BookSide::Ask => {
                for (_price, queue) in self.bids.range(taker.canonical_price..).rev() {
                    for id in queue {
                        let Some(order) = self.orders.get(id).filter(|order| is_active(order))
                        else {
                            continue;
                        };
                        let Some(next) = accumulated.checked_add(order.remaining) else {
                            return true;
                        };
                        accumulated = next;
                        if accumulated >= taker.remaining {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn any_active_crossing_order(
        &self,
        taker_side: BookSide,
        limit: Price,
        mut predicate: impl FnMut(&OrderRecord) -> bool,
    ) -> bool {
        match taker_side {
            BookSide::Bid => {
                for (_price, queue) in self.asks.range(..=limit) {
                    for id in queue {
                        if self
                            .orders
                            .get(id)
                            .filter(|order| is_active(order))
                            .is_some_and(&mut predicate)
                        {
                            return true;
                        }
                    }
                }
            }
            BookSide::Ask => {
                for (_price, queue) in self.bids.range(limit..).rev() {
                    for id in queue {
                        if self
                            .orders
                            .get(id)
                            .filter(|order| is_active(order))
                            .is_some_and(&mut predicate)
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn best_crossing_order(
        &mut self,
        taker_side: BookSide,
        limit: Price,
    ) -> Option<(Price, OrderId)> {
        loop {
            let candidate = match taker_side {
                BookSide::Bid => self
                    .asks
                    .range(..=limit)
                    .next()
                    .map(|(price, queue)| (*price, queue.front().cloned())),
                BookSide::Ask => self
                    .bids
                    .range(limit..)
                    .next_back()
                    .map(|(price, queue)| (*price, queue.front().cloned())),
            };
            let (price, maybe_id) = candidate?;
            let Some(id) = maybe_id else {
                self.remove_level(opposite_side(taker_side), price);
                continue;
            };
            if self.orders.get(&id).is_some_and(is_active) {
                return Some((price, id));
            }
            self.pop_best(taker_side, price, &id);
        }
    }

    fn pop_best(&mut self, taker_side: BookSide, price: Price, expected_id: &str) {
        let side = opposite_side(taker_side);
        let levels = match side {
            BookSide::Bid => &mut self.bids,
            BookSide::Ask => &mut self.asks,
        };
        if let Some(queue) = levels.get_mut(&price) {
            if queue.front().is_some_and(|id| id == expected_id) {
                queue.pop_front();
            } else {
                queue.retain(|id| id != expected_id);
            }
            if queue.is_empty() {
                levels.remove(&price);
            }
        }
    }

    fn remove_level(&mut self, side: BookSide, price: Price) {
        match side {
            BookSide::Bid => {
                self.bids.remove(&price);
            }
            BookSide::Ask => {
                self.asks.remove(&price);
            }
        }
    }

    fn remove_order_from_book(&mut self, side: BookSide, price: Price, order_id: &str) {
        let levels = match side {
            BookSide::Bid => &mut self.bids,
            BookSide::Ask => &mut self.asks,
        };
        if let Some(queue) = levels.get_mut(&price) {
            queue.retain(|id| id != order_id);
            if queue.is_empty() {
                levels.remove(&price);
            }
        }
    }

    fn snapshot_side(&self, side: BookSide, depth: usize, descending: bool) -> Vec<PriceLevel> {
        let iter: Box<dyn Iterator<Item = (&Price, &VecDeque<OrderId>)>> = match (side, descending)
        {
            (BookSide::Bid, true) => Box::new(self.bids.iter().rev()),
            (BookSide::Bid, false) => Box::new(self.bids.iter()),
            (BookSide::Ask, true) => Box::new(self.asks.iter().rev()),
            (BookSide::Ask, false) => Box::new(self.asks.iter()),
        };

        iter.filter_map(|(price, queue)| self.level_from_queue(*price, queue))
            .take(depth)
            .collect()
    }

    fn snapshot_logical(&self, outcome: Outcome, side: Side, depth: usize) -> Vec<PriceLevel> {
        let canonical_levels: Vec<(&Price, &VecDeque<OrderId>)> = match (outcome, side) {
            (Outcome::Yes, Side::Bid) => self.bids.iter().rev().collect(),
            (Outcome::Yes, Side::Ask) => self.asks.iter().collect(),
            (Outcome::No, Side::Bid) => self.asks.iter().collect(),
            (Outcome::No, Side::Ask) => self.bids.iter().rev().collect(),
        };

        canonical_levels
            .into_iter()
            .filter_map(|(_price, queue)| {
                let matching_orders = queue
                    .iter()
                    .filter_map(|id| self.orders.get(id))
                    .filter(|order| {
                        is_active(order) && order.outcome == outcome && order.side == side
                    })
                    .collect::<Vec<_>>();
                let first = matching_orders.first()?;
                let orders = matching_orders
                    .iter()
                    .map(|order| OrderLevel {
                        order_id: order.order_id.clone(),
                        user_id: order.user_id.clone(),
                        remaining: order.remaining,
                    })
                    .collect::<Vec<_>>();
                let total_size = orders.iter().map(|order| order.remaining).sum();
                Some(PriceLevel {
                    price: first.original_price,
                    total_size,
                    orders,
                })
            })
            .take(depth)
            .collect()
    }

    fn level_from_queue(&self, price: Price, queue: &VecDeque<OrderId>) -> Option<PriceLevel> {
        let orders = queue
            .iter()
            .filter_map(|id| self.orders.get(id))
            .filter(|order| is_active(order))
            .map(|order| OrderLevel {
                order_id: order.order_id.clone(),
                user_id: order.user_id.clone(),
                remaining: order.remaining,
            })
            .collect::<Vec<_>>();
        let total_size = orders.iter().map(|order| order.remaining).sum();
        if total_size == 0 {
            None
        } else {
            Some(PriceLevel {
                price,
                total_size,
                orders,
            })
        }
    }
}

fn is_active(order: &OrderRecord) -> bool {
    matches!(
        order.status,
        OrderStatus::New | OrderStatus::PartiallyFilled
    ) && order.remaining > 0
}

fn validate_cancel_fields(cancel: &OrderCancel) -> Option<RejectReason> {
    if cancel.event_id.is_empty() {
        return Some(RejectReason::EmptyEventId);
    }
    if cancel.order_id.is_empty() {
        return Some(RejectReason::EmptyOrderId);
    }
    if cancel.user_id.is_empty() {
        return Some(RejectReason::EmptyUserId);
    }
    None
}

fn cancel_reject_order_id(cancel: &OrderCancel) -> Option<OrderId> {
    Some(cancel.order_id.clone()).filter(|order_id| !order_id.is_empty())
}

fn opposite_side(taker_side: BookSide) -> BookSide {
    match taker_side {
        BookSide::Bid => BookSide::Ask,
        BookSide::Ask => BookSide::Bid,
    }
}

fn canonicalize(outcome: Outcome, side: Side, price: Price) -> CanonicalOrder {
    match (outcome, side) {
        (Outcome::Yes, Side::Bid) => CanonicalOrder {
            side: BookSide::Bid,
            price,
        },
        (Outcome::Yes, Side::Ask) => CanonicalOrder {
            side: BookSide::Ask,
            price,
        },
        (Outcome::No, Side::Bid) => CanonicalOrder {
            side: BookSide::Ask,
            price: ONE - price,
        },
        (Outcome::No, Side::Ask) => CanonicalOrder {
            side: BookSide::Bid,
            price: ONE - price,
        },
    }
}

fn effective_limit(canonical: CanonicalOrder, bps: u32) -> Option<CanonicalOrder> {
    if bps == 0 {
        return Some(canonical);
    }
    let bps = bps as u128;
    let price = match canonical.side {
        BookSide::Bid => {
            canonical
                .price
                .checked_mul(10_000 + bps)?
                .checked_add(9_999)?
                / 10_000
        }
        BookSide::Ask => canonical.price.checked_mul(10_000 - bps)? / 10_000,
    };
    Some(CanonicalOrder {
        side: canonical.side,
        price: price.clamp(MIN_PRICE, MAX_PRICE),
    })
}

#[cfg(test)]
fn cents(cents: u128) -> Price {
    ONE * cents / 100
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(
        id: &str,
        user: &str,
        outcome: Outcome,
        side: Side,
        price: Price,
        size: Quantity,
    ) -> OrderEvent {
        OrderEvent::OrderCreate(OrderCreate {
            event_id: format!("event-{id}"),
            order_id: id.to_string(),
            user_id: user.to_string(),
            market_id: DEFAULT_MARKET_ID,
            outcome,
            side,
            order_type: OrderType::Limit,
            price,
            size,
            time_in_force: TimeInForce::Gtc,
            post_only: false,
            max_slippage_bps: 0,
            expires_at_ms: None,
        })
    }

    fn with_market(event: OrderEvent, market_id: u32) -> OrderEvent {
        let OrderEvent::OrderCreate(mut create) = event else {
            unreachable!()
        };
        create.market_id = market_id;
        OrderEvent::OrderCreate(create)
    }

    fn market(
        id: &str,
        user: &str,
        outcome: Outcome,
        side: Side,
        price: Price,
        size: Quantity,
    ) -> OrderEvent {
        let OrderEvent::OrderCreate(mut event) = create(id, user, outcome, side, price, size)
        else {
            unreachable!()
        };
        event.order_type = OrderType::Market;
        OrderEvent::OrderCreate(event)
    }

    fn engine() -> Engine {
        Engine::new(EngineConfig::default())
    }

    #[test]
    fn canonicalizes_all_four_user_forms() {
        assert_eq!(
            canonicalize(Outcome::Yes, Side::Bid, cents(30)),
            CanonicalOrder {
                side: BookSide::Bid,
                price: cents(30)
            }
        );
        assert_eq!(
            canonicalize(Outcome::Yes, Side::Ask, cents(17)),
            CanonicalOrder {
                side: BookSide::Ask,
                price: cents(17)
            }
        );
        assert_eq!(
            canonicalize(Outcome::No, Side::Bid, cents(70)),
            CanonicalOrder {
                side: BookSide::Ask,
                price: cents(30)
            }
        );
        assert_eq!(
            canonicalize(Outcome::No, Side::Ask, cents(83)),
            CanonicalOrder {
                side: BookSide::Bid,
                price: cents(17)
            }
        );
    }

    #[test]
    fn matches_yes_bid_against_no_bid_from_brief() {
        let mut engine = engine();
        assert_eq!(
            engine
                .process(create(
                    "yes-bid",
                    "u1",
                    Outcome::Yes,
                    Side::Bid,
                    cents(30),
                    ONE
                ))
                .kind,
            ResultKind::Rested
        );
        let result = engine.process(create(
            "no-bid",
            "u2",
            Outcome::No,
            Side::Bid,
            cents(70),
            ONE,
        ));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades.len(), 1);
        assert_eq!(result.trades[0].yes_price, cents(30));
        assert_eq!(result.trades[0].taker_display_price, cents(70));
    }

    #[test]
    fn matches_yes_ask_against_no_ask_from_brief() {
        let mut engine = engine();
        engine.process(create(
            "yes-ask",
            "u1",
            Outcome::Yes,
            Side::Ask,
            cents(17),
            ONE,
        ));
        let result = engine.process(create(
            "no-ask",
            "u2",
            Outcome::No,
            Side::Ask,
            cents(83),
            ONE,
        ));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades[0].yes_price, cents(17));
        assert_eq!(result.trades[0].taker_display_price, cents(83));
    }

    #[test]
    fn matches_same_outcome_bid_ask_from_brief() {
        let mut engine = engine();
        engine.process(create(
            "yes-ask",
            "u1",
            Outcome::Yes,
            Side::Ask,
            cents(17),
            ONE,
        ));
        let result = engine.process(create(
            "yes-bid",
            "u2",
            Outcome::Yes,
            Side::Bid,
            cents(17),
            ONE,
        ));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades[0].yes_price, cents(17));
    }

    #[test]
    fn maker_price_execution_uses_resting_order_price() {
        let mut engine = engine();
        engine.process(create(
            "ask",
            "maker",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        let result = engine.process(create(
            "bid",
            "taker",
            Outcome::Yes,
            Side::Bid,
            cents(60),
            ONE,
        ));
        assert_eq!(result.trades[0].yes_price, cents(40));
    }

    #[test]
    fn fifo_within_price_level() {
        let mut engine = engine();
        engine.process(create(
            "ask-1",
            "u1",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        engine.process(create(
            "ask-2",
            "u2",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        let result = engine.process(create("bid", "u3", Outcome::Yes, Side::Bid, cents(40), ONE));
        assert_eq!(result.trades[0].maker_order_id, "ask-1");
        assert_eq!(engine.order("ask-2").unwrap().status, OrderStatus::New);
    }

    #[test]
    fn partial_fill_rests_gtc_residual() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let result = engine.process(create(
            "bid",
            "u2",
            Outcome::Yes,
            Side::Bid,
            cents(40),
            ONE * 2,
        ));
        assert_eq!(result.kind, ResultKind::PartiallyFilled);
        assert_eq!(engine.order("bid").unwrap().remaining, ONE);
        assert_eq!(
            engine.order("bid").unwrap().status,
            OrderStatus::PartiallyFilled
        );
    }

    #[test]
    fn ioc_expires_residual_without_resting() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let OrderEvent::OrderCreate(mut bid) =
            create("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE * 2)
        else {
            unreachable!()
        };
        bid.time_in_force = TimeInForce::Ioc;
        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.kind, ResultKind::Expired);
        assert_eq!(engine.order("bid").unwrap().status, OrderStatus::Expired);
        assert!(engine.snapshot(10).canonical_bids.is_empty());
    }

    #[test]
    fn fok_rejects_without_mutation_when_not_fully_fillable() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let OrderEvent::OrderCreate(mut bid) =
            create("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE * 2)
        else {
            unreachable!()
        };
        bid.time_in_force = TimeInForce::Fok;
        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.reason, Some(RejectReason::FokNotFillable));
        assert_eq!(engine.order("ask").unwrap().remaining, ONE);
    }

    #[test]
    fn fok_fills_atomically_when_depth_is_available() {
        let mut engine = engine();
        engine.process(create(
            "ask-1",
            "u1",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        engine.process(create(
            "ask-2",
            "u2",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        let OrderEvent::OrderCreate(mut bid) =
            create("bid", "u3", Outcome::Yes, Side::Bid, cents(40), ONE * 2)
        else {
            unreachable!()
        };
        bid.time_in_force = TimeInForce::Fok;

        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades.len(), 2);
        assert!(engine.snapshot(10).canonical_asks.is_empty());
    }

    #[test]
    fn post_only_rejects_if_crossing() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let OrderEvent::OrderCreate(mut bid) =
            create("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE)
        else {
            unreachable!()
        };
        bid.post_only = true;
        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.reason, Some(RejectReason::PostOnlyWouldCross));
        assert_eq!(engine.order("ask").unwrap().remaining, ONE);
    }

    #[test]
    fn post_only_is_invalid_for_non_resting_orders() {
        let mut engine = engine();
        let OrderEvent::OrderCreate(mut bid) =
            create("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE)
        else {
            unreachable!()
        };
        bid.time_in_force = TimeInForce::Ioc;
        bid.post_only = true;

        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.reason, Some(RejectReason::InvalidPostOnly));
    }

    #[test]
    fn market_order_never_rests_and_cancels_residual() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let result = engine.process(market(
            "bid",
            "u2",
            Outcome::Yes,
            Side::Bid,
            cents(40),
            ONE * 2,
        ));
        assert_eq!(result.kind, ResultKind::Expired);
        assert_eq!(engine.order("bid").unwrap().status, OrderStatus::Expired);
        assert!(engine.snapshot(10).canonical_bids.is_empty());
    }

    #[test]
    fn market_no_liquidity_rejects() {
        let mut engine = engine();
        let result = engine.process(market("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE));
        assert_eq!(result.kind, ResultKind::Rejected);
        assert_eq!(result.reason, Some(RejectReason::NoLiquidity));
    }

    #[test]
    fn slippage_widens_market_bid_limit() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(41), ONE));
        let OrderEvent::OrderCreate(mut bid) =
            market("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE)
        else {
            unreachable!()
        };
        bid.max_slippage_bps = 250;
        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades[0].yes_price, cents(41));
    }

    #[test]
    fn slippage_widens_market_ask_limit() {
        let mut engine = engine();
        engine.process(create("bid", "u1", Outcome::Yes, Side::Bid, cents(59), ONE));
        let OrderEvent::OrderCreate(mut ask) =
            market("ask", "u2", Outcome::Yes, Side::Ask, cents(60), ONE)
        else {
            unreachable!()
        };
        ask.max_slippage_bps = 250;
        let result = engine.process(OrderEvent::OrderCreate(ask));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades[0].yes_price, cents(59));
    }

    #[test]
    fn slippage_clamps_at_price_bounds() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, MAX_PRICE, ONE));
        let OrderEvent::OrderCreate(mut bid) =
            market("bid", "u2", Outcome::Yes, Side::Bid, MAX_PRICE, ONE)
        else {
            unreachable!()
        };
        bid.max_slippage_bps = 10_000;
        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades[0].yes_price, MAX_PRICE);
    }

    #[test]
    fn slippage_above_max_bps_rejects_with_invalid_slippage() {
        let mut engine = engine();
        let OrderEvent::OrderCreate(mut bid) =
            market("bid", "u1", Outcome::Yes, Side::Bid, cents(40), ONE)
        else {
            unreachable!()
        };
        bid.max_slippage_bps = 10_001;
        let result = engine.process(OrderEvent::OrderCreate(bid));
        assert_eq!(result.kind, ResultKind::Rejected);
        assert_eq!(result.reason, Some(RejectReason::InvalidSlippage));
    }

    #[test]
    fn mixed_outcome_sweep_emits_correct_display_prices() {
        let mut engine = engine();
        // Three resting NO bids at NO=70¢ (canonical ask 30¢) and NO=65¢ (canonical ask 35¢).
        engine.process(create(
            "no-bid-70",
            "maker-a",
            Outcome::No,
            Side::Bid,
            cents(70),
            ONE,
        ));
        engine.process(create(
            "no-bid-65",
            "maker-b",
            Outcome::No,
            Side::Bid,
            cents(65),
            ONE,
        ));
        engine.process(create(
            "yes-ask-32",
            "maker-c",
            Outcome::Yes,
            Side::Ask,
            cents(32),
            ONE,
        ));

        // YES bid at 35¢ for 3 units should sweep canonical asks 30¢, 32¢, 35¢ in price-time priority.
        let result = engine.process(create(
            "yes-bid",
            "taker",
            Outcome::Yes,
            Side::Bid,
            cents(35),
            ONE * 3,
        ));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades.len(), 3);

        // First trade: canonical ask 30¢ from no-bid-70.
        assert_eq!(result.trades[0].maker_order_id, "no-bid-70");
        assert_eq!(result.trades[0].yes_price, cents(30));
        assert_eq!(result.trades[0].taker_display_price, cents(30));
        assert_eq!(result.trades[0].maker_display_price, cents(70));

        // Second trade: canonical ask 32¢ from yes-ask-32.
        assert_eq!(result.trades[1].maker_order_id, "yes-ask-32");
        assert_eq!(result.trades[1].yes_price, cents(32));
        assert_eq!(result.trades[1].taker_display_price, cents(32));
        assert_eq!(result.trades[1].maker_display_price, cents(32));

        // Third trade: canonical ask 35¢ from no-bid-65.
        assert_eq!(result.trades[2].maker_order_id, "no-bid-65");
        assert_eq!(result.trades[2].yes_price, cents(35));
        assert_eq!(result.trades[2].taker_display_price, cents(35));
        assert_eq!(result.trades[2].maker_display_price, cents(65));
    }

    #[test]
    fn self_trade_rejects_even_when_other_makers_could_fill_first() {
        // Self maker sits BEHIND a better-priced other maker; a taker that would
        // sweep the other maker first and then touch the self order must still be
        // rejected as a whole, with the better other maker preserved.
        let mut engine = engine();
        engine.process(create(
            "ask-other",
            "maker",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        engine.process(create(
            "ask-self",
            "taker",
            Outcome::Yes,
            Side::Ask,
            cents(45),
            ONE,
        ));
        let result = engine.process(create(
            "bid",
            "taker",
            Outcome::Yes,
            Side::Bid,
            cents(50),
            ONE * 2,
        ));
        assert_eq!(result.reason, Some(RejectReason::SelfTradePrevented));
        assert!(result.trades.is_empty());
        assert_eq!(engine.order("ask-other").unwrap().remaining, ONE);
        assert_eq!(engine.order("ask-self").unwrap().remaining, ONE);
    }

    #[test]
    fn self_trade_rejects_whole_taker_before_any_fill() {
        let mut engine = engine();
        engine.process(create(
            "ask-own",
            "u1",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        engine.process(create(
            "ask-other",
            "u2",
            Outcome::Yes,
            Side::Ask,
            cents(41),
            ONE,
        ));
        let result = engine.process(create("bid", "u1", Outcome::Yes, Side::Bid, cents(50), ONE));
        assert_eq!(result.reason, Some(RejectReason::SelfTradePrevented));
        assert!(result.trades.is_empty());
        assert_eq!(engine.order("ask-own").unwrap().remaining, ONE);
        assert_eq!(engine.order("ask-other").unwrap().remaining, ONE);
    }

    #[test]
    fn cancel_requires_owner() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let result = engine.process(OrderEvent::OrderCancel(OrderCancel {
            event_id: "cancel".to_string(),
            order_id: "ask".to_string(),
            user_id: "u2".to_string(),
        }));
        assert_eq!(result.reason, Some(RejectReason::WrongUser));
        assert_eq!(engine.order("ask").unwrap().status, OrderStatus::New);
    }

    #[test]
    fn cancel_terminal_order_rejects_without_mutation() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        engine.process(create("bid", "u2", Outcome::Yes, Side::Bid, cents(40), ONE));

        let result = engine.process(OrderEvent::OrderCancel(OrderCancel {
            event_id: "cancel-filled".to_string(),
            order_id: "ask".to_string(),
            user_id: "u1".to_string(),
        }));

        assert_eq!(result.reason, Some(RejectReason::TerminalOrder));
        assert_eq!(engine.order("ask").unwrap().status, OrderStatus::Filled);
    }

    #[test]
    fn cancel_active_order() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let result = engine.process(OrderEvent::OrderCancel(OrderCancel {
            event_id: "cancel".to_string(),
            order_id: "ask".to_string(),
            user_id: "u1".to_string(),
        }));
        assert_eq!(result.kind, ResultKind::Canceled);
        assert_eq!(engine.order("ask").unwrap().status, OrderStatus::Canceled);
    }

    #[test]
    fn canceled_own_order_does_not_trigger_self_trade_prevention() {
        let mut engine = engine();
        engine.process(create(
            "ask-own",
            "u1",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));
        engine.process(OrderEvent::OrderCancel(OrderCancel {
            event_id: "cancel-own".to_string(),
            order_id: "ask-own".to_string(),
            user_id: "u1".to_string(),
        }));
        engine.process(create(
            "ask-other",
            "u2",
            Outcome::Yes,
            Side::Ask,
            cents(40),
            ONE,
        ));

        let result = engine.process(create("bid", "u1", Outcome::Yes, Side::Bid, cents(40), ONE));
        assert_eq!(result.kind, ResultKind::Filled);
        assert_eq!(result.trades[0].maker_order_id, "ask-other");
    }

    #[test]
    fn market_router_routes_create_cancel_and_snapshot_by_market() {
        let mut router = MarketRouter::new();
        let result = router.process(with_market(
            create("m2-ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE),
            2,
        ));
        assert_eq!(result.kind, ResultKind::Rested);
        assert_eq!(result.sequence, 1);
        assert_eq!(router.order_market("m2-ask"), Some(2));
        assert!(router.snapshot(DEFAULT_MARKET_ID, 10).is_none());
        assert_eq!(router.snapshot(2, 10).unwrap().canonical_asks.len(), 1);

        let cancel = router.process(OrderEvent::OrderCancel(OrderCancel {
            event_id: "event-m2-cancel".to_string(),
            order_id: "m2-ask".to_string(),
            user_id: "u1".to_string(),
        }));
        assert_eq!(cancel.kind, ResultKind::Canceled);
        assert_eq!(cancel.sequence, 2);
        assert!(router.snapshot(2, 10).unwrap().canonical_asks.is_empty());
    }

    #[test]
    fn market_router_uses_global_sequences_across_markets() {
        let mut router = MarketRouter::new();
        let first = router.process(with_market(
            create("m1-bid", "u1", Outcome::Yes, Side::Bid, cents(30), ONE),
            1,
        ));
        let second = router.process(with_market(
            create("m2-bid", "u2", Outcome::Yes, Side::Bid, cents(30), ONE),
            2,
        ));

        assert_eq!(first.sequence, 1);
        assert_eq!(second.sequence, 2);
        assert_eq!(router.snapshot(1, 10).unwrap().sequence, 1);
        assert_eq!(router.snapshot(2, 10).unwrap().sequence, 2);
    }

    #[test]
    fn market_router_rejects_duplicate_order_id_across_markets() {
        let mut router = MarketRouter::new();
        router.process(with_market(
            create("same-id", "u1", Outcome::Yes, Side::Bid, cents(30), ONE),
            1,
        ));
        let OrderEvent::OrderCreate(mut duplicate) = with_market(
            create("same-id", "u2", Outcome::Yes, Side::Bid, cents(31), ONE),
            2,
        ) else {
            unreachable!()
        };
        duplicate.event_id = "event-same-id-second-market".to_string();
        let result = router.process(OrderEvent::OrderCreate(duplicate));

        assert_eq!(result.reason, Some(RejectReason::DuplicateOrderId));
        assert!(router.snapshot(2, 10).is_none());
    }

    #[test]
    fn market_router_rejects_duplicate_event_conflict_across_markets() {
        let mut router = MarketRouter::new();
        let event = with_market(
            create("m1-order", "u1", Outcome::Yes, Side::Bid, cents(30), ONE),
            1,
        );
        let first = router.process(event.clone());
        let replay = router.process(event);
        assert_eq!(first, replay);

        let OrderEvent::OrderCreate(mut changed) = with_market(
            create("m2-order", "u2", Outcome::Yes, Side::Bid, cents(30), ONE),
            2,
        ) else {
            unreachable!()
        };
        changed.event_id = "event-m1-order".to_string();
        let conflict = router.process(OrderEvent::OrderCreate(changed));

        assert_eq!(conflict.reason, Some(RejectReason::DuplicateEventConflict));
        assert!(router.snapshot(2, 10).is_none());
    }

    #[test]
    fn market_router_validates_malformed_unknown_cancel_before_lookup() {
        let mut router = MarketRouter::new();
        let result = router.process(OrderEvent::OrderCancel(OrderCancel {
            event_id: "bad-cancel".to_string(),
            order_id: String::new(),
            user_id: "u1".to_string(),
        }));

        assert_eq!(result.reason, Some(RejectReason::EmptyOrderId));
    }

    #[test]
    fn duplicate_event_same_payload_replays_cached_result() {
        let mut engine = engine();
        let event = create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE);
        let first = engine.process(event.clone());
        let second = engine.process(event);
        assert_eq!(first, second);
        assert_eq!(engine.event_log().len(), 1);
    }

    #[test]
    fn duplicate_event_changed_payload_rejects_conflict() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let OrderEvent::OrderCreate(mut changed) =
            create("other", "u2", Outcome::Yes, Side::Ask, cents(41), ONE)
        else {
            unreachable!()
        };
        changed.event_id = "event-ask".to_string();
        let result = engine.process(OrderEvent::OrderCreate(changed));
        assert_eq!(result.reason, Some(RejectReason::DuplicateEventConflict));
    }

    #[test]
    fn duplicate_order_id_rejects() {
        let mut engine = engine();
        engine.process(create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE));
        let OrderEvent::OrderCreate(mut event) =
            create("ask", "u1", Outcome::Yes, Side::Ask, cents(41), ONE)
        else {
            unreachable!()
        };
        event.event_id = "new-event".to_string();
        let result = engine.process(OrderEvent::OrderCreate(event));
        assert_eq!(result.reason, Some(RejectReason::DuplicateOrderId));
    }

    #[test]
    fn gtd_expiration_is_explicit_and_deterministic() {
        let mut engine = engine();
        let OrderEvent::OrderCreate(mut event) =
            create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE)
        else {
            unreachable!()
        };
        event.time_in_force = TimeInForce::Gtd;
        event.expires_at_ms = Some(10);
        engine.process(OrderEvent::OrderCreate(event));
        assert!(engine.expire(9).is_empty());
        let expired = engine.expire(10);
        assert_eq!(expired.len(), 1);
        assert_eq!(engine.order("ask").unwrap().status, OrderStatus::Expired);
    }

    #[test]
    fn duplicate_expiry_command_returns_cached_result() {
        let mut engine = engine();
        let OrderEvent::OrderCreate(mut event) =
            create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE)
        else {
            unreachable!()
        };
        event.time_in_force = TimeInForce::Gtd;
        event.expires_at_ms = Some(10);
        engine.process(OrderEvent::OrderCreate(event));

        let expired = engine.expire(10);
        let command_log_len = engine.command_log().len();
        let repeated = engine.expire(10);

        assert_eq!(repeated, expired);
        assert_eq!(engine.command_log().len(), command_log_len);
    }

    #[test]
    fn duplicate_expiry_event_id_with_different_payload_rejects() {
        let mut engine = engine();
        let first = ExpireCommand {
            event_id: "expire-custom".to_string(),
            market_id: Some(1),
            now_ms: 10,
        };
        let changed = ExpireCommand {
            event_id: "expire-custom".to_string(),
            market_id: Some(1),
            now_ms: 11,
        };

        assert!(
            engine
                .process_command(EngineCommand::Expire { command: first })
                .is_empty()
        );
        let result = engine.process_command(EngineCommand::Expire { command: changed });

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].reason, Some(RejectReason::DuplicateEventConflict));
    }

    #[test]
    fn command_log_replays_expiry_commands() {
        let mut engine = engine();
        let OrderEvent::OrderCreate(mut event) =
            create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE)
        else {
            unreachable!()
        };
        event.time_in_force = TimeInForce::Gtd;
        event.expires_at_ms = Some(10);
        engine.process(OrderEvent::OrderCreate(event));
        engine.expire(10);

        let replay = Engine::replay_commands(engine.command_log());
        assert_eq!(replay.snapshot.canonical_asks.len(), 0);
        assert_eq!(replay.results.last().unwrap().kind, ResultKind::Expired);
    }

    #[test]
    fn router_duplicate_expiry_command_returns_cached_result() {
        let mut router = MarketRouter::new();
        let OrderEvent::OrderCreate(mut event) = with_market(
            create("m2-ask", "u2", Outcome::Yes, Side::Ask, cents(40), ONE),
            2,
        ) else {
            unreachable!()
        };
        event.time_in_force = TimeInForce::Gtd;
        event.expires_at_ms = Some(10);
        router.process(OrderEvent::OrderCreate(event));

        let expired = router.expire_all(10);
        let command_log_len = router.command_log().len();
        let repeated = router.expire_all(10);

        assert_eq!(repeated, expired);
        assert_eq!(router.command_log().len(), command_log_len);
    }

    #[test]
    fn router_expiry_uses_global_sequence_and_replays() {
        let mut router = MarketRouter::new();
        let OrderEvent::OrderCreate(mut first) = with_market(
            create("m1-ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE),
            1,
        ) else {
            unreachable!()
        };
        first.time_in_force = TimeInForce::Gtd;
        first.expires_at_ms = Some(10);
        let OrderEvent::OrderCreate(mut second) = with_market(
            create("m2-ask", "u2", Outcome::Yes, Side::Ask, cents(40), ONE),
            2,
        ) else {
            unreachable!()
        };
        second.time_in_force = TimeInForce::Gtd;
        second.expires_at_ms = Some(10);

        assert_eq!(router.process(OrderEvent::OrderCreate(first)).sequence, 1);
        assert_eq!(router.process(OrderEvent::OrderCreate(second)).sequence, 2);
        let expired = router.expire_all(10);
        assert_eq!(expired.len(), 2);
        assert_eq!(expired[0].sequence, 3);
        assert_eq!(expired[1].sequence, 4);

        let replay = MarketRouter::replay_commands(router.command_log());
        assert!(replay.snapshots.iter().all(|entry| {
            entry.snapshot.canonical_bids.is_empty() && entry.snapshot.canonical_asks.is_empty()
        }));
    }

    #[test]
    fn non_gtd_orders_ignore_expiry_field() {
        let mut engine = engine();
        let OrderEvent::OrderCreate(mut event) =
            create("ask", "u1", Outcome::Yes, Side::Ask, cents(40), ONE)
        else {
            unreachable!()
        };
        event.expires_at_ms = Some(10);
        engine.process(OrderEvent::OrderCreate(event));

        let expired = engine.expire(10);
        assert!(expired.is_empty());
        assert_eq!(engine.order("ask").unwrap().status, OrderStatus::New);
    }

    #[test]
    fn rejects_invalid_price_bounds() {
        let mut engine = engine();
        let result = engine.process(create("bad", "u1", Outcome::Yes, Side::Ask, 1, ONE));
        assert_eq!(result.reason, Some(RejectReason::InvalidPrice));
    }

    #[test]
    fn serde_accepts_brief_json_numbers() {
        let raw = r#"{
          "type": "order_create",
          "event_id": "01J9X8K2QF6N4P5V7B3R9C2D1E",
          "order_id": "0x9a",
          "user_id": "0xcF",
          "market_id": 1,
          "outcome": "YES",
          "side": "BID",
          "order_type": "LIMIT",
          "price": 999000000000000000,
          "size": 1000000000000000000,
          "time_in_force": "GTC",
          "post_only": false,
          "max_slippage_bps": 0
        }"#;
        let event: OrderEvent = serde_json::from_str(raw).unwrap();
        let OrderEvent::OrderCreate(create) = event else {
            unreachable!()
        };
        assert_eq!(create.price, 999_000_000_000_000_000);
        assert_eq!(create.size, ONE);
    }
}
