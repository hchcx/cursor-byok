use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use url::{Host, Url};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum Kind {
    Magpie,
    #[serde(rename = "CPAMC")]
    Cpamc,
}

// Only the private SQLite setting contains tokens. Never return this type to the UI.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Gateway {
    pub origin: String,
    pub kind: Kind,
    pub token: String,
}

pub(crate) fn origin(raw: &str) -> Result<String> {
    let bad = || Error::Config("expected local gateway origin".into());
    let mut url = Url::parse(raw.trim()).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(bad());
    }
    match url.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() => (),
        Some(Host::Ipv6(ip)) if ip.is_loopback() => (),
        Some(Host::Domain("localhost")) => url.set_host(Some("127.0.0.1")).map_err(|_| bad())?,
        _ => return Err(bad()),
    }
    Ok(url.origin().ascii_serialization())
}

#[derive(Clone, Serialize)]
pub(crate) struct Window {
    label: String,
    remaining: Option<f64>,
    credits: Option<f64>,
    resets_at: Option<i64>,
    expired: Option<bool>,
}
#[derive(Clone, Serialize)]
pub(crate) struct Account {
    pub provider: String,
    #[serde(skip)]
    identity: Option<String>,
    origins: Vec<String>,
    windows: Vec<Window>,
    expired: Option<bool>,
}
#[derive(Clone, Default, Serialize)]
pub(crate) struct Report {
    pub accounts: Vec<Account>,
    errors: Vec<(String, &'static str)>,
    checked_at: i64,
}

type Cached = (Vec<Gateway>, Instant, Report);
#[derive(Default)]
pub(crate) struct QuotaService(Mutex<Option<Cached>>);
impl QuotaService {
    pub async fn report(&self, gateways: &[Gateway]) -> Report {
        let mut cache = self.0.lock().await;
        if let Some((previous, at, report)) = cache.as_ref() {
            if previous == gateways && at.elapsed() < Duration::from_secs(30) {
                return report.clone();
            }
        }
        let mut report = Report {
            checked_at: chrono::Utc::now().timestamp_millis(),
            ..Default::default()
        };
        let mut seen = HashMap::<(String, String), usize>::new();
        let mut unique = std::collections::HashSet::new();
        let targets: Vec<_> = gateways
            .iter()
            .filter(|g| unique.insert(&g.origin))
            .collect();
        let results = futures_util::future::join_all(targets.iter().map(|g| async move {
            tokio::time::timeout(Duration::from_secs(4), fetch(g))
                .await
                .unwrap_or(Err("timeout"))
        }))
        .await;
        for (gateway, result) in targets.into_iter().zip(results) {
            let entries = match result {
                Ok(entries) => entries,
                Err(reason) => {
                    report.errors.push((gateway.origin.clone(), reason));
                    continue;
                }
            };
            if entries.is_empty() || entries.iter().any(|entry| entry.windows.is_empty()) {
                report.errors.push((gateway.origin.clone(), "unavailable"));
            }
            for entry in entries {
                if let Some(id) = &entry.identity {
                    let key = (entry.provider.clone(), id.clone());
                    if let Some(&index) = seen.get(&key) {
                        let old = &mut report.accounts[index];
                        if !old.origins.contains(&gateway.origin) {
                            old.origins.push(gateway.origin.clone());
                        }
                        for window in entry.windows {
                            if !old.windows.iter().any(|w| w.label == window.label) {
                                old.windows.push(window);
                            }
                        }
                        old.expired = old.expired.or(entry.expired);
                        continue;
                    }
                    seen.insert(key, report.accounts.len());
                }
                report.accounts.push(entry);
            }
        }
        *cache = Some((gateways.to_owned(), Instant::now(), report.clone()));
        report
    }
}

async fn fetch(g: &Gateway) -> std::result::Result<Vec<Account>, &'static str> {
    let local = origin(&g.origin).map_err(|_| "invalid")?;
    if g.kind == Kind::Cpamc && g.token.trim().is_empty() {
        return Err("authorization");
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| "connection")?;
    // CPAMC installations without embedded quota metadata are explicitly unsupported.
    // Never use the management api-call proxy, credential files or upstream OAuth endpoints.
    let paths: &[&str] = match g.kind {
        Kind::Magpie => &["/v1/magpie/quotas"],
        Kind::Cpamc => &["/v8/management/auth-files", "/v0/management/auth-files"],
    };
    for path in paths {
        let mut request = client.get(format!("{local}{path}"));
        if !g.token.is_empty() {
            request = request.bearer_auth(&g.token);
        }
        let mut response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                "timeout"
            } else {
                "connection"
            }
        })?;
        match response.status().as_u16() {
            200 => (),
            404 => continue,
            401 | 403 => return Err("authorization"),
            _ => return Err("connection"),
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "connection")? {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err("invalid");
            }
            bytes.extend_from_slice(&chunk);
        }
        let data: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid")?;
        let entries = data["data"]
            .as_array()
            .or_else(|| data["files"].as_array())
            .or_else(|| data.as_array())
            .ok_or("invalid")?;
        return Ok(entries
            .iter()
            .filter(|item| item["disabled"] != true)
            .map(|item| parse(item, &local))
            .collect());
    }
    Err("unavailable")
}

fn timestamp(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(if n < 10_000_000_000 {
            n.saturating_mul(1000)
        } else {
            n
        });
    }
    chrono::DateTime::parse_from_rfc3339(v.as_str()?)
        .ok()
        .map(|time| time.timestamp_millis())
}
fn parse(item: &Value, local: &str) -> Account {
    let provider = ["provider", "type"]
        .iter()
        .find_map(|k| item[k].as_str())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let provider = match provider.as_str() {
        "codex" => "openai".into(),
        "claude" => "anthropic".into(),
        _ => provider,
    };
    let identity = if provider.is_empty() {
        None
    } else {
        ["account_id", "accountId", "user_id"]
            .iter()
            .find_map(|k| {
                item[k]
                    .as_str()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(|v| format!("{}:{v}", if *k == "user_id" { "user" } else { "account" }))
            })
            .or_else(|| {
                ["email", "user"].iter().find_map(|k| {
                    item[k]
                        .as_str()
                        .map(str::trim)
                        .filter(|v| v.contains('@') && !v.contains('*') && !v.contains(' '))
                        .map(|v| format!("email:{}", v.to_ascii_lowercase()))
                })
            })
    };
    let now = chrono::Utc::now().timestamp_millis();
    let expired = item["expired"].as_bool().or_else(|| {
        ["expires_at", "expiresAt", "expired"]
            .iter()
            .find_map(|k| timestamp(&item[k]))
            .map(|at| at <= now)
    });
    let quota = item.get("quota").unwrap_or(item);
    let mut windows = Vec::new();
    let mut push = |label: &str, w: &Value| {
        let label = match label.trim().to_ascii_lowercase().as_str() {
            "5h" | "5 hours" | "five_hour" => "5h",
            "7d" | "7 days" | "seven_day" | "weekly" => "7d",
            "credit" | "credits" => "Credits",
            _ => return,
        };
        let resets_at = ["resetsAt", "resets_at", "reset_at"]
            .iter()
            .find_map(|k| timestamp(&w[k]));
        let credits = if label == "Credits" {
            w["balance"]
                .as_f64()
                .or_else(|| {
                    w["balance"]
                        .as_str()?
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                })
                .or(w["remaining"].as_f64())
                .or(w.as_f64())
        } else {
            None
        };
        let remaining = if credits.is_some() {
            None
        } else {
            w["remaining"]
                .as_f64()
                .or_else(|| {
                    let used = ["used", "used_percent", "utilization"]
                        .iter()
                        .find_map(|k| w[k].as_f64())
                        .or_else(|| {
                            Some(
                                100. * w["amount"].as_f64()?
                                    / w["limit"].as_f64().filter(|v| *v > 0.)?,
                            )
                        })?;
                    Some(100. - used)
                })
                .map(|v| v.clamp(0., 100.))
        };
        if remaining.is_none() && credits.is_none() {
            return;
        }
        windows.push(Window {
            label: label.to_owned(),
            credits,
            remaining,
            resets_at,
            expired: w["expired"]
                .as_bool()
                .or_else(|| resets_at.map(|at| at <= now)),
        });
    };
    for w in quota["windows"].as_array().into_iter().flatten() {
        push(w["name"].as_str().unwrap_or_default(), w);
    }
    for key in ["five_hour", "seven_day", "credits", "5h", "7d"] {
        push(key, &quota[key]);
    }
    for key in ["primary_window", "secondary_window"] {
        let window = &quota["rate_limit"][key];
        match window["limit_window_seconds"].as_i64() {
            Some(18000) => push("5h", window),
            Some(604800) => push("7d", window),
            _ => (),
        }
    }
    Account {
        provider,
        identity,
        origins: vec![local.into()],
        windows,
        expired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn authorize_loopback_only() {
        for bad in [
            "http://remote.test",
            "http://localhost@evil.com",
            "http://127.0.0.1/?token=x",
            "http://127.0.0.1/v1",
            "http://user:pass@localhost",
        ] {
            assert!(origin(bad).is_err());
        }
        assert_eq!(
            origin("http://localhost:9000/").unwrap(),
            "http://127.0.0.1:9000"
        );
    }
    #[tokio::test]
    async fn concurrent_reports_cache_and_deduplicate_only_stable_accounts() {
        use axum::{routing::get, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let mut gateways = Vec::new();
        for _ in 0..2 {
            let count = hits.clone();
            let app=Router::new().route("/v1/magpie/quotas",get(move || async move {
                count.fetch_add(1,Ordering::Relaxed);
                Json(json!({"data":[{"provider":"p","account_id":"same","windows":[{"name":"5h","used":20}]},{"provider":"p","name":"ambiguous","windows":[{"name":"7d","remaining":10}]}]}))
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            gateways.push(Gateway {
                origin: format!("http://{}", listener.local_addr().unwrap()),
                kind: Kind::Magpie,
                token: String::new(),
            });
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        }
        let service = QuotaService::default();
        let (a, b) = tokio::join!(service.report(&gateways), service.report(&gateways));
        assert_eq!(a.accounts.len(), 3);
        assert_eq!(b.accounts[0].origins.len(), 2);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn timeout_does_not_hide_authorized_local_accounts() {
        use axum::{http::HeaderMap, routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cpamc = Gateway {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            kind: Kind::Cpamc,
            token: "mock".into(),
        };
        let app=Router::new().route("/v0/management/auth-files",get(|headers:HeaderMap|async move {
            assert_eq!(headers["authorization"],"Bearer mock");
            Json(json!({"files":[{"provider":"codex","account_id":"fake-account","quota":{"credits":{"balance":"5.2"},"rate_limit":{"primary_window":{"used_percent":25,"limit_window_seconds":18000,"reset_at":100}}}}]}))
        }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow = Gateway {
            origin: format!("http://{}", stalled.local_addr().unwrap()),
            kind: Kind::Magpie,
            token: String::new(),
        };
        let report = QuotaService::default()
            .report(&[slow, cpamc.clone(), cpamc])
            .await;
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].1, "timeout");
        assert_eq!(report.accounts.len(), 1);
        assert_eq!(report.accounts[0].windows[0].credits, Some(5.2));
        assert_eq!(report.accounts[0].windows[1].remaining, Some(75.));
        assert_eq!(report.accounts[0].windows[1].expired, Some(true));
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("fake-account"));
    }
}
