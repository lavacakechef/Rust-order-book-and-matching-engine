use binary_outcome_orderbook::{Engine, EngineConfig, ONE, OrderEvent, ResultKind};

#[test]
fn brief_create_payload_deserializes_and_processes() {
    let raw = r#"{
      "type": "order_create",
      "event_id": "01J9X8K2QF6N4P5V7B3R9C2D1E",
      "order_id": "0x9a368daa473ae04b0d8cfe175a346d43299b1eaf92cd62fd2110f9125b9ce7da",
      "user_id": "0xcF63C5a7BbE49169CC5F28979B7B953d1045C56f",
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
    let mut engine = Engine::new(EngineConfig::default());
    let result = engine.process(event);

    assert_eq!(result.kind, ResultKind::Rested);
    assert_eq!(
        engine
            .order("0x9a368daa473ae04b0d8cfe175a346d43299b1eaf92cd62fd2110f9125b9ce7da")
            .unwrap()
            .remaining,
        ONE
    );
}

#[test]
fn brief_cancel_payload_deserializes_and_processes() {
    let mut engine = Engine::new(EngineConfig::default());
    let create: OrderEvent = serde_json::from_str(
        r#"{
          "type": "order_create",
          "event_id": "create",
          "order_id": "order-1",
          "user_id": "user-1",
          "market_id": 1,
          "outcome": "YES",
          "side": "ASK",
          "order_type": "LIMIT",
          "price": "400000000000000000",
          "size": "1000000000000000000",
          "time_in_force": "GTC"
        }"#,
    )
    .unwrap();
    engine.process(create);

    let cancel: OrderEvent = serde_json::from_str(
        r#"{
          "type": "order_cancel",
          "event_id": "cancel",
          "order_id": "order-1",
          "user_id": "user-1"
        }"#,
    )
    .unwrap();
    let result = engine.process(cancel);
    assert_eq!(result.kind, ResultKind::Canceled);
}
