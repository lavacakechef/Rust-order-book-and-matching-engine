use binary_outcome_orderbook::{
    Engine, EngineConfig, MarketRouter, ONE, OrderCancel, OrderCreate, OrderEvent, OrderType,
    Outcome, Side, TimeInForce,
};
use criterion::{Criterion, criterion_group, criterion_main};

fn cents(value: u128) -> u128 {
    ONE * value / 100
}

fn event(id: usize, side: Side, price: u128) -> OrderEvent {
    OrderEvent::OrderCreate(OrderCreate {
        event_id: format!("event-{id}"),
        order_id: format!("order-{id}"),
        user_id: format!("user-{}", id % 64),
        market_id: 1,
        outcome: Outcome::Yes,
        side,
        order_type: OrderType::Limit,
        price,
        size: ONE,
        time_in_force: TimeInForce::Gtc,
        post_only: false,
        max_slippage_bps: 0,
        expires_at_ms: None,
    })
}

fn market_event(id: usize, market_id: u32, side: Side, price: u128) -> OrderEvent {
    let OrderEvent::OrderCreate(mut create) = event(id, side, price) else {
        unreachable!()
    };
    create.market_id = market_id;
    OrderEvent::OrderCreate(create)
}

fn cancel_event(id: usize) -> OrderEvent {
    OrderEvent::OrderCancel(OrderCancel {
        event_id: format!("cancel-event-{id}"),
        order_id: format!("order-{id}"),
        user_id: format!("user-{}", id % 64),
    })
}

fn insert_only(c: &mut Criterion) {
    c.bench_function("insert_only", |b| {
        b.iter(|| {
            let mut engine = Engine::new(EngineConfig::default());
            for i in 0..1_000 {
                engine.process(event(i, Side::Bid, cents(20 + (i % 20) as u128)));
            }
        })
    });
}

fn cancel_only(c: &mut Criterion) {
    c.bench_function("cancel_only", |b| {
        b.iter(|| {
            let mut engine = Engine::new(EngineConfig::default());
            for i in 0..1_000 {
                engine.process(event(i, Side::Bid, cents(20 + (i % 20) as u128)));
            }
            for i in 0..1_000 {
                engine.process(cancel_event(i));
            }
        })
    });
}

fn single_sweep(c: &mut Criterion) {
    c.bench_function("single_sweep", |b| {
        b.iter(|| {
            let mut engine = Engine::new(EngineConfig::default());
            for i in 0..1_000 {
                engine.process(event(i, Side::Ask, cents(40)));
            }
            let mut sweep = match event(10_000, Side::Bid, cents(40)) {
                OrderEvent::OrderCreate(event) => event,
                _ => unreachable!(),
            };
            sweep.size = ONE * 1_000;
            engine.process(OrderEvent::OrderCreate(sweep));
        })
    });
}

fn many_price_levels(c: &mut Criterion) {
    c.bench_function("many_price_levels", |b| {
        b.iter(|| {
            let mut engine = Engine::new(EngineConfig::default());
            for i in 0..1_000 {
                engine.process(event(i, Side::Ask, cents(1 + (i % 99) as u128)));
            }
            engine.snapshot(50)
        })
    });
}

fn mixed_replay(c: &mut Criterion) {
    c.bench_function("mixed_replay", |b| {
        let events = (0..1_000)
            .map(|i| {
                let side = if i % 3 == 0 { Side::Ask } else { Side::Bid };
                event(i, side, cents(30 + (i % 30) as u128))
            })
            .collect::<Vec<_>>();
        b.iter(|| {
            let mut engine = Engine::new(EngineConfig::default());
            for event in events.iter().cloned() {
                engine.process(event);
            }
        })
    });
}

fn multi_market_route(c: &mut Criterion) {
    c.bench_function("multi_market_route", |b| {
        b.iter(|| {
            let mut router = MarketRouter::new();
            for i in 0..1_000 {
                let market_id = 1 + (i % 16) as u32;
                router.process(market_event(
                    i,
                    market_id,
                    Side::Bid,
                    cents(20 + (i % 20) as u128),
                ));
            }
            router.snapshots(5)
        })
    });
}

criterion_group!(
    benches,
    insert_only,
    cancel_only,
    single_sweep,
    many_price_levels,
    mixed_replay,
    multi_market_route
);
criterion_main!(benches);
