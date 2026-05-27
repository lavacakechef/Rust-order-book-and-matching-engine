use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    response::{Html, IntoResponse},
    routing::{get, post},
};
use binary_outcome_orderbook::{
    BookSnapshot, DEFAULT_MARKET_ID, EngineResult, MarketRouter, OrderEvent, RouterSnapshot, Trade,
};
use clap::Parser;
use serde::Deserialize;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
};
use tower_http::trace::TraceLayer;

#[derive(Debug, Parser)]
struct Args {
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
    host: IpAddr,
    #[arg(long, default_value_t = 3000)]
    port: u16,
}

#[derive(Clone)]
struct AppState {
    router: Arc<Mutex<MarketRouter>>,
}

#[derive(Debug, Deserialize)]
struct ExpireRequest {
    now_ms: u64,
    market_id: Option<u32>,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=warn".into()),
        )
        .init();

    let state = AppState {
        router: Arc::new(Mutex::new(MarketRouter::with_market_ids([
            DEFAULT_MARKET_ID,
        ]))),
    };
    let app = build_app(state);

    let addr = SocketAddr::new(args.host, args.port);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind demo-ui listener");
    println!("demo-ui listening on http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("serve demo-ui");
}

fn build_app(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/healthz", get(healthz))
        .route("/events", post(process_event))
        .route("/batch", post(process_batch))
        .route("/expire", post(expire))
        .route("/reset", post(reset))
        .route("/snapshot", get(snapshot))
        .route("/snapshot/:market_id", get(snapshot_market))
        .route("/snapshots", get(snapshots))
        .route("/trades", get(trades))
        .route("/trades/:market_id", get(trades_market))
        .route("/markets", get(markets))
        .layer(DefaultBodyLimit::max(1_048_576))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn index() -> impl IntoResponse {
    Html(INDEX_HTML)
}

async fn healthz() -> &'static str {
    "ok"
}

async fn process_event(
    State(state): State<AppState>,
    Json(event): Json<OrderEvent>,
) -> Json<EngineResult> {
    Json(state.router.lock().expect("router lock").process(event))
}

async fn process_batch(
    State(state): State<AppState>,
    Json(events): Json<Vec<OrderEvent>>,
) -> Json<Vec<EngineResult>> {
    let mut router = state.router.lock().expect("router lock");
    Json(
        events
            .into_iter()
            .map(|event| router.process(event))
            .collect(),
    )
}

async fn expire(
    State(state): State<AppState>,
    Json(request): Json<ExpireRequest>,
) -> Json<Vec<EngineResult>> {
    let mut router = state.router.lock().expect("router lock");
    let results = match request.market_id {
        Some(market_id) => router.expire(market_id, request.now_ms),
        None => router.expire_all(request.now_ms),
    };
    Json(results)
}

async fn reset(State(state): State<AppState>) -> Json<BookSnapshot> {
    let mut router = state.router.lock().expect("router lock");
    *router = MarketRouter::with_market_ids([DEFAULT_MARKET_ID]);
    Json(snapshot_or_empty(&router, DEFAULT_MARKET_ID))
}

async fn snapshot(State(state): State<AppState>) -> Json<BookSnapshot> {
    let router = state.router.lock().expect("router lock");
    Json(snapshot_or_empty(&router, DEFAULT_MARKET_ID))
}

async fn snapshot_market(
    Path(market_id): Path<u32>,
    State(state): State<AppState>,
) -> Json<BookSnapshot> {
    let router = state.router.lock().expect("router lock");
    Json(snapshot_or_empty(&router, market_id))
}

async fn snapshots(State(state): State<AppState>) -> Json<Vec<RouterSnapshot>> {
    Json(state.router.lock().expect("router lock").snapshots(20))
}

async fn trades(State(state): State<AppState>) -> Json<Vec<Trade>> {
    let router = state.router.lock().expect("router lock");
    Json(
        router
            .trades(DEFAULT_MARKET_ID)
            .map_or_else(Vec::new, <[Trade]>::to_vec),
    )
}

async fn trades_market(
    Path(market_id): Path<u32>,
    State(state): State<AppState>,
) -> Json<Vec<Trade>> {
    let router = state.router.lock().expect("router lock");
    Json(
        router
            .trades(market_id)
            .map_or_else(Vec::new, <[Trade]>::to_vec),
    )
}

async fn markets(State(state): State<AppState>) -> Json<Vec<u32>> {
    let mut market_ids = state.router.lock().expect("router lock").market_ids();
    market_ids.sort_unstable();
    Json(market_ids)
}

fn snapshot_or_empty(router: &MarketRouter, market_id: u32) -> BookSnapshot {
    router.snapshot(market_id, 20).unwrap_or(BookSnapshot {
        sequence: 0,
        depth: 20,
        canonical_bids: Vec::new(),
        canonical_asks: Vec::new(),
        yes_bids: Vec::new(),
        yes_asks: Vec::new(),
        no_bids: Vec::new(),
        no_asks: Vec::new(),
    })
}

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Binary Outcome Orderbook</title>
  <style>
    :root {
      color-scheme: light;
      --bg: #f7f8fb;
      --panel: #ffffff;
      --ink: #15202b;
      --muted: #617083;
      --line: #d9e0ea;
      --bid: #0b7a53;
      --ask: #a23737;
      --accent: #2457c5;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      font-family: Inter, ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      background: var(--bg);
      color: var(--ink);
    }
    header {
      padding: 18px 24px 12px;
      border-bottom: 1px solid var(--line);
      background: var(--panel);
      display: flex;
      justify-content: space-between;
      gap: 16px;
      align-items: center;
    }
    h1 { margin: 0; font-size: 21px; letter-spacing: 0; }
    button, select, input, textarea {
      font: inherit;
      border: 1px solid var(--line);
      border-radius: 6px;
      background: white;
      color: var(--ink);
    }
    button {
      padding: 8px 11px;
      cursor: pointer;
      background: var(--accent);
      border-color: var(--accent);
      color: white;
      font-weight: 650;
    }
    button.secondary { background: white; color: var(--ink); border-color: var(--line); }
    main {
      display: grid;
      grid-template-columns: minmax(320px, 390px) minmax(0, 1fr);
      gap: 16px;
      padding: 16px;
    }
    section {
      background: var(--panel);
      border: 1px solid var(--line);
      border-radius: 8px;
      padding: 14px;
    }
    h2 { margin: 0 0 10px; font-size: 15px; }
    label { display: grid; gap: 5px; font-size: 12px; color: var(--muted); font-weight: 650; }
    input, select { width: 100%; padding: 8px; }
    textarea {
      width: 100%;
      min-height: 220px;
      resize: vertical;
      padding: 10px;
      font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
      font-size: 12px;
    }
    .form-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 10px; }
    .actions { display: flex; gap: 8px; flex-wrap: wrap; margin-top: 10px; }
    .books {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: 12px;
    }
    .wide { grid-column: 1 / -1; }
    table { width: 100%; border-collapse: collapse; font-size: 12px; }
    th, td { text-align: right; padding: 6px 5px; border-bottom: 1px solid #eef2f6; }
    th:first-child, td:first-child { text-align: left; }
    .bid { color: var(--bid); }
    .ask { color: var(--ask); }
    pre {
      margin: 0;
      white-space: pre-wrap;
      word-break: break-word;
      background: #0f1720;
      color: #dbe7f3;
      border-radius: 6px;
      padding: 10px;
      max-height: 300px;
      overflow: auto;
      font-size: 12px;
    }
    @media (max-width: 900px) {
      main { grid-template-columns: 1fr; }
      .books { grid-template-columns: 1fr; }
    }
  </style>
</head>
<body>
  <header>
    <h1>Binary Outcome Orderbook</h1>
    <div class="actions">
      <button class="secondary" id="refresh">Refresh</button>
      <button class="secondary" id="reset">Reset</button>
    </div>
  </header>
  <main>
    <div>
      <section>
        <h2>Order</h2>
        <div class="form-grid">
          <label>Outcome<select id="outcome"><option>YES</option><option>NO</option></select></label>
          <label>Side<select id="side"><option>BID</option><option>ASK</option></select></label>
          <label>Type<select id="orderType"><option>LIMIT</option><option>MARKET</option></select></label>
          <label>TIF<select id="tif"><option>GTC</option><option>IOC</option><option>FOK</option><option>GTD</option></select></label>
          <label>Market ID<input id="marketId" value="1" /></label>
          <label>Price<input id="price" value="0.300" /></label>
          <label>Size<input id="size" value="1.0" /></label>
          <label>User<input id="user" value="user-a" /></label>
          <label>Order ID<input id="orderId" value="order-1" /></label>
          <label>Slippage bps<input id="slippage" value="0" /></label>
          <label>Expires ms<input id="expires" placeholder="GTD only" /></label>
        </div>
        <label style="margin-top:10px"><span><input id="postOnly" type="checkbox" style="width:auto" /> Post only</span></label>
        <div class="actions">
          <button id="submitOrder">Submit Order</button>
          <button class="secondary" id="cancelOrder">Cancel Order</button>
          <button class="secondary" id="expire">Expire Now</button>
        </div>
      </section>
      <section style="margin-top:12px">
        <h2>Batch JSON</h2>
        <textarea id="batch">[
  {
    "type": "order_create",
    "event_id": "seed-yes-bid",
    "order_id": "yes-bid",
    "user_id": "alice",
    "market_id": 1,
    "outcome": "YES",
    "side": "BID",
    "order_type": "LIMIT",
    "price": "300000000000000000",
    "size": "1000000000000000000",
    "time_in_force": "GTC",
    "post_only": false,
    "max_slippage_bps": 0
  },
  {
    "type": "order_create",
    "event_id": "seed-no-bid",
    "order_id": "no-bid",
    "user_id": "bob",
    "market_id": 1,
    "outcome": "NO",
    "side": "BID",
    "order_type": "LIMIT",
    "price": "700000000000000000",
    "size": "1000000000000000000",
    "time_in_force": "GTC",
    "post_only": false,
    "max_slippage_bps": 0
  }
]</textarea>
        <div class="actions"><button id="runBatch">Run Batch</button></div>
      </section>
    </div>
    <div class="books">
      <section><h2>YES Bids</h2><div id="yesBids"></div></section>
      <section><h2>YES Asks</h2><div id="yesAsks"></div></section>
      <section><h2>NO Bids</h2><div id="noBids"></div></section>
      <section><h2>NO Asks</h2><div id="noAsks"></div></section>
      <section><h2>Canonical Bids</h2><div id="canonicalBids"></div></section>
      <section><h2>Canonical Asks</h2><div id="canonicalAsks"></div></section>
      <section class="wide"><h2>Last Result</h2><pre id="lastResult">{}</pre></section>
      <section class="wide"><h2>Trades</h2><pre id="trades">[]</pre></section>
    </div>
  </main>
  <script>
    const ONE = 1000000000000000000n;
    const $ = (id) => document.getElementById(id);
    function weiDecimal(input) {
      const [wholeRaw, fracRaw = ""] = input.trim().split(".");
      const whole = BigInt(wholeRaw || "0");
      const frac = (fracRaw + "0".repeat(18)).slice(0, 18);
      return (whole * ONE + BigInt(frac || "0")).toString();
    }
    function nextEventId(prefix) {
      return `${prefix}-${Date.now()}-${Math.floor(Math.random() * 100000)}`;
    }
    function marketId() {
      return Number($("marketId").value || 1);
    }
    function orderPayload() {
      const tif = $("tif").value;
      const payload = {
        type: "order_create",
        event_id: nextEventId("create"),
        order_id: $("orderId").value,
        user_id: $("user").value,
        market_id: marketId(),
        outcome: $("outcome").value,
        side: $("side").value,
        order_type: $("orderType").value,
        price: weiDecimal($("price").value),
        size: weiDecimal($("size").value),
        time_in_force: tif,
        post_only: $("postOnly").checked,
        max_slippage_bps: Number($("slippage").value || 0)
      };
      if (tif === "GTD" && $("expires").value) payload.expires_at_ms = Number($("expires").value);
      return payload;
    }
    function cancelPayload() {
      return {
        type: "order_cancel",
        event_id: nextEventId("cancel"),
        order_id: $("orderId").value,
        user_id: $("user").value
      };
    }
    async function postJson(url, body) {
      const res = await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
      const json = await res.json();
      $("lastResult").textContent = JSON.stringify(json, null, 2);
      await refresh();
    }
    function renderLevels(levels, cls) {
      if (!levels.length) return "<table><tbody><tr><td>empty</td></tr></tbody></table>";
      return `<table><thead><tr><th>price</th><th>size</th><th>orders</th></tr></thead><tbody>${levels.map(level => `<tr class="${cls}"><td>${level.price}</td><td>${level.total_size}</td><td>${level.orders.length}</td></tr>`).join("")}</tbody></table>`;
    }
    async function refresh() {
      const snap = await (await fetch(`/snapshot/${marketId()}`)).json();
      $("yesBids").innerHTML = renderLevels(snap.yes_bids, "bid");
      $("yesAsks").innerHTML = renderLevels(snap.yes_asks, "ask");
      $("noBids").innerHTML = renderLevels(snap.no_bids, "bid");
      $("noAsks").innerHTML = renderLevels(snap.no_asks, "ask");
      $("canonicalBids").innerHTML = renderLevels(snap.canonical_bids, "bid");
      $("canonicalAsks").innerHTML = renderLevels(snap.canonical_asks, "ask");
      $("trades").textContent = JSON.stringify(await (await fetch(`/trades/${marketId()}`)).json(), null, 2);
    }
    $("submitOrder").addEventListener("click", () => postJson("/events", orderPayload()));
    $("cancelOrder").addEventListener("click", () => postJson("/events", cancelPayload()));
    $("expire").addEventListener("click", () => postJson("/expire", { now_ms: Date.now(), market_id: marketId() }));
    $("runBatch").addEventListener("click", () => postJson("/batch", JSON.parse($("batch").value)));
    $("refresh").addEventListener("click", refresh);
    $("reset").addEventListener("click", () => postJson("/reset", {}));
    $("marketId").addEventListener("change", refresh);
    refresh();
  </script>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use serde::de::DeserializeOwned;
    use serde_json::json;
    use tower::ServiceExt;

    fn app() -> Router {
        build_app(AppState {
            router: Arc::new(Mutex::new(MarketRouter::with_market_ids([
                DEFAULT_MARKET_ID,
            ]))),
        })
    }

    async fn json_body<T: DeserializeOwned>(response: axum::response::Response) -> T {
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        serde_json::from_slice(&bytes).expect("decode response json")
    }

    #[tokio::test]
    async fn batch_endpoint_matches_and_exposes_snapshot_and_trades() {
        let app = app();
        let batch = json!([
            {
                "type": "order_create",
                "event_id": "api-1",
                "order_id": "ask",
                "user_id": "maker",
                "market_id": 1,
                "outcome": "YES",
                "side": "ASK",
                "order_type": "LIMIT",
                "price": "400000000000000000",
                "size": "1000000000000000000",
                "time_in_force": "GTC"
            },
            {
                "type": "order_create",
                "event_id": "api-2",
                "order_id": "bid",
                "user_id": "taker",
                "market_id": 1,
                "outcome": "YES",
                "side": "BID",
                "order_type": "LIMIT",
                "price": "400000000000000000",
                "size": "1000000000000000000",
                "time_in_force": "IOC"
            }
        ]);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(batch.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let results: Vec<EngineResult> = json_body(response).await;
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[1].kind,
            binary_outcome_orderbook::ResultKind::Filled
        );

        let response = app
            .clone()
            .oneshot(Request::get("/snapshot").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let snapshot: BookSnapshot = json_body(response).await;
        assert!(snapshot.canonical_bids.is_empty());
        assert!(snapshot.canonical_asks.is_empty());

        let response = app
            .oneshot(Request::get("/trades").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let trades: Vec<Trade> = json_body(response).await;
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].yes_price, 400_000_000_000_000_000);
    }

    #[tokio::test]
    async fn health_endpoint_is_available() {
        let response = app()
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn oversized_json_payload_is_rejected() {
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(format!("[{}]", " ".repeat(1_048_577))))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn reset_endpoint_clears_book_state() {
        let app = app();
        let event = json!({
            "type": "order_create",
            "event_id": "api-reset-1",
            "order_id": "ask",
            "user_id": "maker",
            "market_id": 1,
            "outcome": "YES",
            "side": "ASK",
            "order_type": "LIMIT",
            "price": "400000000000000000",
            "size": "1000000000000000000",
            "time_in_force": "GTC"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/events")
                    .header("content-type", "application/json")
                    .body(Body::from(event.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/reset")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let snapshot: BookSnapshot = json_body(response).await;
        assert!(snapshot.canonical_asks.is_empty());
    }

    #[tokio::test]
    async fn market_specific_endpoints_route_non_default_market() {
        let app = app();
        let event = json!({
            "type": "order_create",
            "event_id": "api-market-2",
            "order_id": "m2-ask",
            "user_id": "maker",
            "market_id": 2,
            "outcome": "YES",
            "side": "ASK",
            "order_type": "LIMIT",
            "price": "400000000000000000",
            "size": "1000000000000000000",
            "time_in_force": "GTC"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/events")
                    .header("content-type", "application/json")
                    .body(Body::from(event.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(Request::get("/markets").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let markets: Vec<u32> = json_body(response).await;
        assert_eq!(markets, vec![1, 2]);

        let response = app
            .clone()
            .oneshot(Request::get("/snapshot/2").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let snapshot: BookSnapshot = json_body(response).await;
        assert_eq!(snapshot.canonical_asks.len(), 1);

        let cancel = json!({
            "type": "order_cancel",
            "event_id": "api-market-2-cancel",
            "order_id": "m2-ask",
            "user_id": "maker"
        });
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/events")
                    .header("content-type", "application/json")
                    .body(Body::from(cancel.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let result: EngineResult = json_body(response).await;
        assert_eq!(result.kind, binary_outcome_orderbook::ResultKind::Canceled);

        let response = app
            .oneshot(Request::get("/snapshot/2").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let snapshot: BookSnapshot = json_body(response).await;
        assert!(snapshot.canonical_asks.is_empty());
    }
}
