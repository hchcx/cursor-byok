use super::ControlService;
use crate::{
    cursor::services::provider_quotas::{origin, Gateway, Kind, QuotaService, Report},
    model::pricing::Catalog,
    store::Store,
    Error, Result,
};
use axum::{
    extract::{Query, State},
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::{Local, Months, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Mutex;

const SNAPSHOT: &str = "billing.catalog";
const OPTIONS: &str = "billing.options";
const GATEWAYS: &str = "billing.gateways";
#[derive(Default)]
struct Billing {
    catalog: Mutex<Option<Arc<Catalog>>>,
    sync: Mutex<()>,
    edit: Mutex<()>,
    quotas: QuotaService,
}
impl Billing {
    async fn catalog(&self, store: &Store) -> Result<Arc<Catalog>> {
        let mut current = self.catalog.lock().await;
        if let Some(snapshot) = current.as_ref() {
            return Ok(snapshot.clone());
        }
        let snapshot = Arc::new(
            store
                .billing_setting::<Catalog>(SNAPSHOT)
                .await?
                .unwrap_or_default()
                .0,
        );
        *current = Some(snapshot.clone());
        Ok(snapshot)
    }
}

pub(super) fn router() -> Router<ControlService> {
    Router::new()
        .route("/__byok-api__/api/billing", get(usage))
        .route(
            "/__byok-api__/api/billing/options",
            get(options).put(save_options),
        )
        .route("/__byok-api__/api/billing/sync", post(sync))
        .route(
            "/__byok-api__/api/billing/gateways",
            get(gateways).put(edit_gateway),
        )
        .route("/__byok-api__/api/billing/quotas", get(quotas))
        .layer(Extension(Arc::new(Billing::default())))
}

#[derive(Default, Serialize, Deserialize)]
struct Options {
    automatic: bool,
    fallback: bool,
}
async fn options(
    State(s): State<ControlService>,
    Extension(b): Extension<Arc<Billing>>,
) -> Result<Json<Value>> {
    let (settings, _) = s
        .store
        .billing_setting::<Options>(OPTIONS)
        .await?
        .unwrap_or_default();
    Ok(Json(
        json!({"settings":settings,"synced":b.catalog(&s.store).await?.synced}),
    ))
}
async fn save_options(
    State(s): State<ControlService>,
    Json(options): Json<Options>,
) -> Result<Json<Options>> {
    s.store.save_billing_setting(OPTIONS, &options).await?;
    Ok(Json(options))
}
#[derive(Deserialize)]
struct Sync {
    automatic: bool,
}
async fn sync(
    State(s): State<ControlService>,
    Extension(b): Extension<Arc<Billing>>,
    Json(input): Json<Sync>,
) -> Result<Json<Value>> {
    let _guard = b.sync.lock().await;
    let current = b.catalog(&s.store).await?;
    if input.automatic {
        let (options, _) = s
            .store
            .billing_setting::<Options>(OPTIONS)
            .await?
            .unwrap_or_default();
        if !options.automatic
            || current
                .synced
                .iter()
                .all(|at| at.is_some_and(|at| crate::store::now_ms() - at < 86_400_000))
        {
            return Ok(Json(Value::Null));
        }
    }
    let mut next = (*current).clone();
    let results = next.sync().await?;
    if results.contains(&true) {
        s.store.save_billing_setting(SNAPSHOT, &next).await?;
        *b.catalog.lock().await = Some(Arc::new(next));
    }
    Ok(Json(json!(results)))
}

#[derive(Deserialize)]
struct Range {
    month: Option<String>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    model_hashes: Option<String>,
    call_id: Option<String>,
}
fn month_range(month: &str) -> Result<(i64, i64)> {
    let bad = || Error::Config("invalid calendar month".into());
    let first = NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").map_err(|_| bad())?;
    let midnight = |date: NaiveDate| {
        // Some time zones advance clocks at midnight. Use the first valid minute.
        (0..=180)
            .find_map(|min| {
                Local
                    .from_local_datetime(
                        &(date.and_hms_opt(0, 0, 0)? + chrono::Duration::minutes(min)),
                    )
                    .earliest()
            })
            .map(|dt| dt.timestamp_millis())
            .ok_or_else(bad)
    };
    Ok((
        midnight(first)?,
        midnight(first.checked_add_months(Months::new(1)).ok_or_else(bad)?)?,
    ))
}
async fn usage(
    State(s): State<ControlService>,
    Extension(b): Extension<Arc<Billing>>,
    Query(q): Query<Range>,
) -> Result<Json<Value>> {
    let (start, end) = match (q.month, q.start_ms, q.end_ms) {
        (Some(month), _, _) => month_range(&month)?,
        (_, Some(start), Some(end)) if end > start => (start, end),
        _ if q.call_id.is_some() => (0, 0),
        _ => return Err(Error::Config("expected billing month or range".into())),
    };
    let catalog = b.catalog(&s.store).await?;
    let (options, updated) = s
        .store
        .billing_setting::<Options>(OPTIONS)
        .await?
        .unwrap_or_default();
    let custom = if options.fallback {
        Some(
            s.store
                .billing_setting("token_pricing")
                .await?
                .unwrap_or((Default::default(), updated)),
        )
    } else {
        None
    };
    let mut rows = s
        .store
        .billed_usage(start, end, q.model_hashes.as_deref(), q.call_id.as_deref())
        .await?;
    for row in &mut rows {
        row.price = catalog.resolve_call(&row.provider, &row.model, row.tokens, custom);
        if row.missing_usage < row.calls {
            row.usd = row.price.and_then(|p| p.estimate(row.tokens));
        }
    }
    Ok(Json(json!(rows)))
}

async fn load_gateways(store: &Store) -> Result<Vec<Gateway>> {
    Ok(store
        .billing_setting::<Vec<Gateway>>(GATEWAYS)
        .await?
        .unwrap_or_default()
        .0)
}
fn public_gateways(items: &[Gateway]) -> Json<Value> {
    Json(Value::Array(
        items
            .iter()
            .map(|g| json!({"kind":g.kind,"origin":g.origin,"authorized":!g.token.is_empty()}))
            .collect(),
    ))
}
async fn gateways(State(s): State<ControlService>) -> Result<Json<Value>> {
    Ok(public_gateways(&load_gateways(&s.store).await?))
}
#[derive(Deserialize)]
struct Edit {
    origin: String,
    kind: Kind,
    token: Option<String>,
    remove: bool,
}
async fn edit_gateway(
    State(s): State<ControlService>,
    Extension(b): Extension<Arc<Billing>>,
    Json(input): Json<Edit>,
) -> Result<Json<Value>> {
    let local = origin(&input.origin)?;
    let _guard = b.edit.lock().await;
    let mut items = load_gateways(&s.store).await?;
    items.retain(|g| g.origin != local);
    if !input.remove {
        let token = input.token.unwrap_or_default().trim().to_owned();
        if items.len() >= 16
            || (input.kind == Kind::Cpamc && token.is_empty())
            || token.len() > 4096
            || token.chars().any(char::is_control)
        {
            return Err(Error::Config("invalid gateway settings".into()));
        }
        items.push(Gateway {
            origin: local,
            kind: input.kind,
            token,
        });
    }
    s.store.save_billing_setting(GATEWAYS, &items).await?;
    Ok(public_gateways(&items))
}
async fn quotas(
    State(s): State<ControlService>,
    Extension(b): Extension<Arc<Billing>>,
) -> Result<Json<Report>> {
    let gateways = load_gateways(&s.store).await?;
    Ok(Json(b.quotas.report(&gateways).await))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn months_are_adjacent_across_year_and_leap_day() {
        for (a, b) in [("2024-02", "2024-03"), ("2024-12", "2025-01")] {
            assert_eq!(month_range(a).unwrap().1, month_range(b).unwrap().0);
        }
        assert!(month_range("2025-13").is_err());
    }
    #[test]
    fn never_returns_gateway_tokens() {
        let list = public_gateways(&[Gateway {
            origin: "http://127.0.0.1".into(),
            kind: Kind::Cpamc,
            token: "fake-secret".into(),
        }]);
        assert!(!list.0.to_string().contains("fake-secret"));
    }
}
