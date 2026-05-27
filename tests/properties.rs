use binary_outcome_orderbook::{
    BookSnapshot, Engine, EngineCommand, EngineConfig, ExpireCommand, ONE, OrderCancel,
    OrderCreate, OrderEvent, OrderLevel, OrderType, Outcome, Price, PriceLevel, Quantity, Side,
    TimeInForce,
};
use proptest::prelude::*;
use std::collections::HashSet;

#[derive(Debug, Clone)]
enum StreamOp {
    Create {
        id: u64,
        user: u64,
        outcome: Outcome,
        side: Side,
        cents: u128,
        units: u128,
    },
    Cancel {
        id: u64,
        user: u64,
    },
}

#[derive(Debug, Clone)]
struct RefOrder {
    order_id: String,
    user_id: String,
    outcome: Outcome,
    side: Side,
    price: Price,
    remaining: Quantity,
    sequence: u64,
}

#[derive(Debug, Default)]
struct ReferenceBook {
    sequence: u64,
    known_order_ids: HashSet<String>,
    active: Vec<RefOrder>,
}

fn cents(value: u128) -> Price {
    ONE * value / 100
}

fn simple_order_event() -> impl Strategy<Value = OrderEvent> {
    simple_stream_op().prop_map(|op| event_from_op(1, op))
}

fn simple_engine_command() -> impl Strategy<Value = EngineCommand> {
    prop_oneof![
        simple_order_event().prop_map(|event| EngineCommand::OrderEvent { event }),
        (1u64..120).prop_map(|now_ms| EngineCommand::Expire {
            command: ExpireCommand {
                event_id: format!("expire-command-{now_ms}"),
                market_id: Some(1),
                now_ms,
            },
        }),
    ]
}

fn simple_stream_op() -> impl Strategy<Value = StreamOp> {
    prop_oneof![
        (
            1u64..80,
            1u64..8,
            prop_oneof![Just(Outcome::Yes), Just(Outcome::No)],
            prop_oneof![Just(Side::Bid), Just(Side::Ask)],
            1u128..99,
            1u128..5,
        )
            .prop_map(|(id, user, outcome, side, cents, units)| StreamOp::Create {
                id,
                user,
                outcome,
                side,
                cents,
                units,
            }),
        (1u64..80, 1u64..8).prop_map(|(id, user)| StreamOp::Cancel { id, user }),
    ]
}

fn event_from_op(index: usize, op: StreamOp) -> OrderEvent {
    match op {
        StreamOp::Create {
            id,
            user,
            outcome,
            side,
            cents: price_cents,
            units,
        } => OrderEvent::OrderCreate(OrderCreate {
            event_id: format!("event-{index}-{id}"),
            order_id: format!("order-{id}"),
            user_id: format!("user-{user}"),
            market_id: 1,
            outcome,
            side,
            order_type: OrderType::Limit,
            price: cents(price_cents),
            size: ONE * units,
            time_in_force: TimeInForce::Gtc,
            post_only: false,
            max_slippage_bps: 0,
            expires_at_ms: None,
        }),
        StreamOp::Cancel { id, user } => OrderEvent::OrderCancel(OrderCancel {
            event_id: format!("cancel-{index}-{id}"),
            order_id: format!("order-{id}"),
            user_id: format!("user-{user}"),
        }),
    }
}

impl ReferenceBook {
    fn process(&mut self, event: OrderEvent) {
        self.sequence += 1;
        match event {
            OrderEvent::OrderCreate(create) => self.process_create(create),
            OrderEvent::OrderCancel(cancel) => self.process_cancel(cancel),
        }
    }

    fn process_create(&mut self, create: OrderCreate) {
        if self.known_order_ids.contains(&create.order_id) {
            return;
        }
        self.known_order_ids.insert(create.order_id.clone());

        let mut taker = RefOrder {
            order_id: create.order_id,
            user_id: create.user_id,
            outcome: create.outcome,
            side: create.side,
            price: create.price,
            remaining: create.size,
            sequence: self.sequence,
        };

        if self
            .active
            .iter()
            .any(|maker| maker.user_id == taker.user_id && crosses(&taker, maker))
        {
            return;
        }

        while taker.remaining > 0 {
            let Some(index) = self.best_maker_index(&taker) else {
                break;
            };
            let fill_size = taker.remaining.min(self.active[index].remaining);
            taker.remaining -= fill_size;
            self.active[index].remaining -= fill_size;
            if self.active[index].remaining == 0 {
                self.active.remove(index);
            }
        }

        if taker.remaining > 0 {
            self.active.push(taker);
        }
    }

    fn process_cancel(&mut self, cancel: OrderCancel) {
        if let Some(index) = self
            .active
            .iter()
            .position(|order| order.order_id == cancel.order_id && order.user_id == cancel.user_id)
        {
            self.active.remove(index);
        }
    }

    fn best_maker_index(&self, taker: &RefOrder) -> Option<usize> {
        let wants_yes = buys_yes(taker);
        self.active
            .iter()
            .enumerate()
            .filter(|(_, maker)| crosses(taker, maker))
            .min_by(|(_, left), (_, right)| {
                let left_price = yes_price(left);
                let right_price = yes_price(right);
                let price_order = if wants_yes {
                    left_price.cmp(&right_price)
                } else {
                    right_price.cmp(&left_price)
                };
                price_order.then(left.sequence.cmp(&right.sequence))
            })
            .map(|(index, _)| index)
    }

    fn snapshot(&self, depth: usize) -> BookSnapshot {
        BookSnapshot {
            sequence: self.sequence,
            depth,
            canonical_bids: self.canonical_levels(true, depth),
            canonical_asks: self.canonical_levels(false, depth),
            yes_bids: self.logical_levels(Outcome::Yes, Side::Bid, true, depth),
            yes_asks: self.logical_levels(Outcome::Yes, Side::Ask, false, depth),
            no_bids: self.logical_levels(Outcome::No, Side::Bid, true, depth),
            no_asks: self.logical_levels(Outcome::No, Side::Ask, false, depth),
        }
    }

    fn canonical_levels(&self, bids: bool, depth: usize) -> Vec<PriceLevel> {
        let mut prices = self
            .active
            .iter()
            .filter(|order| buys_yes(order) == bids)
            .map(yes_price)
            .collect::<Vec<_>>();
        prices.sort_unstable();
        prices.dedup();
        if bids {
            prices.reverse();
        }
        prices
            .into_iter()
            .filter_map(|price| {
                let orders = self
                    .active
                    .iter()
                    .filter(|order| buys_yes(order) == bids && yes_price(order) == price)
                    .map(order_level)
                    .collect::<Vec<_>>();
                price_level(price, orders)
            })
            .take(depth)
            .collect()
    }

    fn logical_levels(
        &self,
        outcome: Outcome,
        side: Side,
        descending: bool,
        depth: usize,
    ) -> Vec<PriceLevel> {
        let mut prices = self
            .active
            .iter()
            .filter(|order| order.outcome == outcome && order.side == side)
            .map(|order| order.price)
            .collect::<Vec<_>>();
        prices.sort_unstable();
        prices.dedup();
        if descending {
            prices.reverse();
        }
        prices
            .into_iter()
            .filter_map(|price| {
                let orders = self
                    .active
                    .iter()
                    .filter(|order| {
                        order.outcome == outcome && order.side == side && order.price == price
                    })
                    .map(order_level)
                    .collect::<Vec<_>>();
                price_level(price, orders)
            })
            .take(depth)
            .collect()
    }
}

fn price_level(price: Price, orders: Vec<OrderLevel>) -> Option<PriceLevel> {
    if orders.is_empty() {
        return None;
    }
    Some(PriceLevel {
        price,
        total_size: orders.iter().map(|order| order.remaining).sum(),
        orders,
    })
}

fn order_level(order: &RefOrder) -> OrderLevel {
    OrderLevel {
        order_id: order.order_id.clone(),
        user_id: order.user_id.clone(),
        remaining: order.remaining,
    }
}

fn buys_yes(order: &RefOrder) -> bool {
    matches!(
        (order.outcome, order.side),
        (Outcome::Yes, Side::Bid) | (Outcome::No, Side::Ask)
    )
}

fn yes_price(order: &RefOrder) -> Price {
    match order.outcome {
        Outcome::Yes => order.price,
        Outcome::No => ONE - order.price,
    }
}

fn crosses(taker: &RefOrder, maker: &RefOrder) -> bool {
    match (taker.outcome == maker.outcome, taker.side, maker.side) {
        (true, Side::Bid, Side::Ask) => taker.price >= maker.price,
        (true, Side::Ask, Side::Bid) => maker.price >= taker.price,
        (false, Side::Bid, Side::Bid) => taker.price + maker.price >= ONE,
        (false, Side::Ask, Side::Ask) => taker.price + maker.price <= ONE,
        _ => false,
    }
}

proptest! {
    #[test]
    fn replay_is_deterministic(events in prop::collection::vec(simple_order_event(), 1..80)) {
        let mut left = Engine::new(EngineConfig::default());
        let mut right = Engine::new(EngineConfig::default());

        let left_results: Vec<_> = events.iter().cloned().map(|event| left.process(event)).collect();
        let right_results: Vec<_> = events.iter().cloned().map(|event| right.process(event)).collect();

        prop_assert_eq!(left_results, right_results);
        prop_assert_eq!(left.snapshot(20), right.snapshot(20));
    }

    #[test]
    fn optimized_engine_matches_independent_reference(ops in prop::collection::vec(simple_stream_op(), 1..80)) {
        let mut engine = Engine::new(EngineConfig::default());
        let mut reference = ReferenceBook::default();

        for (index, op) in ops.into_iter().enumerate() {
            let event = event_from_op(index, op);
            engine.process(event.clone());
            reference.process(event);
            prop_assert_eq!(engine.snapshot(50), reference.snapshot(50));
        }
    }

    #[test]
    fn resting_book_is_never_crossed(events in prop::collection::vec(simple_order_event(), 1..80)) {
        let mut engine = Engine::new(EngineConfig::default());
        for event in events {
            engine.process(event);
            let snapshot = engine.snapshot(1);
            if let (Some(best_bid), Some(best_ask)) = (snapshot.canonical_bids.first(), snapshot.canonical_asks.first()) {
                prop_assert!(best_bid.price < best_ask.price);
            }
        }
    }

    #[test]
    fn duplicate_event_is_stable(event in simple_order_event()) {
        let mut engine = Engine::new(EngineConfig::default());
        let first = engine.process(event.clone());
        let second = engine.process(event);
        prop_assert_eq!(first, second);
        prop_assert_eq!(engine.event_log().len(), 1);
    }

    #[test]
    fn command_log_replay_matches_live(commands in prop::collection::vec(simple_engine_command(), 1..80)) {
        let mut engine = Engine::new(EngineConfig::default());
        for command in commands {
            engine.process_command(command);
        }

        let replay = Engine::replay_commands(engine.command_log());
        prop_assert_eq!(replay.snapshot, engine.snapshot(20));
    }
}
