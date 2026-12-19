use crate::{store::TokenPricingSettings, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum Source {
    #[serde(rename = "models.dev")]
    ModelsDev,
    LiteLLM,
    Custom,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Price {
    pub source: Source,
    pub updated_at: i64,
    // USD per million: fresh input, cache read, cache creation, output.
    pub rates: [Option<f64>; 4],
}

impl Price {
    pub fn estimate(&self, tokens: [i64; 4]) -> Option<f64> {
        let mut total = 0.;
        for (rate, count) in self.rates.into_iter().zip(tokens) {
            if count > 0 {
                total += rate? * (count as f64 / 1_000_000.);
            }
        }
        total.is_finite().then_some(total)
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct Catalog {
    models: BTreeMap<String, Price>,
    lite: BTreeMap<String, Price>,
    pub synced: [Option<i64>; 2],
}

impl Catalog {
    pub fn resolve_call(
        &self,
        provider: &str,
        id: &str,
        tokens: [i64; 4],
        custom: Option<(TokenPricingSettings, i64)>,
    ) -> Option<Price> {
        // Only qualify a bare name for a known first-party endpoint. Never infer a
        // vendor from a custom gateway's URL or its wire protocol.
        let vendor = match provider {
            "https://api.anthropic.com" => Some("anthropic"),
            "https://api.openai.com" => Some("openai"),
            "https://generativelanguage.googleapis.com" => Some("google"),
            _ => None,
        };
        let key = id.trim().to_ascii_lowercase();
        let qualified = vendor.map(|vendor| format!("{vendor}/{key}"));
        let candidates = [&self.models, &self.lite]
            .into_iter()
            .flat_map(|entries| {
                [
                    qualified.as_ref().and_then(|name| entries.get(name)),
                    entries.get(&key),
                ]
            })
            .flatten()
            .copied();
        let mut incomplete = None;
        for price in candidates {
            if price.estimate(tokens).is_some() {
                return Some(price);
            }
            incomplete.get_or_insert(price);
        }
        incomplete.or_else(|| Self::custom_price(custom))
    }
    fn custom_price(custom: Option<(TokenPricingSettings, i64)>) -> Option<Price> {
        let (p, updated_at) = custom?;
        let values = [
            p.input_per_million,
            p.cache_read_per_million,
            p.cache_write_per_million,
            p.output_per_million,
        ];
        values
            .iter()
            .all(|v| v.is_finite() && *v >= 0.)
            .then_some(Price {
                source: Source::Custom,
                updated_at,
                rates: values.map(Some),
            })
    }

    fn update(&mut self, source: Source, data: &Value, updated_at: i64) -> Result<()> {
        let mut next = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        let mut add = |id: String, values: [Option<f64>; 4], factor: f64| {
            let rates = values.map(|r| r.map(|v| v * factor).filter(|v| v.is_finite() && *v >= 0.));
            if id.is_empty() || rates[0].is_none() || rates[3].is_none() {
                return;
            }
            let price = Price {
                source,
                updated_at,
                rates,
            };
            let key = id.to_ascii_lowercase();
            if let Some((_, short)) = key.split_once('/') {
                // A gateway's unqualified model name is safe only when prices agree.
                aliases
                    .entry(short.to_owned())
                    .and_modify(|previous: &mut Option<Price>| {
                        if previous.is_some_and(|p| p.rates != rates) {
                            *previous = None;
                        }
                    })
                    .or_insert(Some(price));
            }
            next.insert(key, price);
        };
        for (name, item) in data.as_object().into_iter().flatten() {
            match source {
                Source::ModelsDev => {
                    for (id, model) in item["models"].as_object().into_iter().flatten() {
                        let cost = &model["cost"];
                        add(
                            format!("{name}/{id}"),
                            ["input", "cache_read", "cache_write", "output"]
                                .map(|key| cost[key].as_f64()),
                            1.,
                        );
                    }
                }
                Source::LiteLLM => add(
                    name.clone(),
                    [
                        "input_cost_per_token",
                        "cache_read_input_token_cost",
                        "cache_creation_input_token_cost",
                        "output_cost_per_token",
                    ]
                    .map(|key| item[key].as_f64()),
                    1_000_000.,
                ),
                Source::Custom => unreachable!(),
            }
        }
        if next.is_empty() {
            return Err(Error::Provider("empty price catalog".into()));
        }
        for (alias, price) in aliases {
            if let Some(p) = price {
                next.entry(alias).or_insert(p);
            }
        }
        match source {
            Source::ModelsDev => {
                self.models = next;
                self.synced[0] = Some(updated_at);
            }
            Source::LiteLLM => {
                self.lite = next;
                self.synced[1] = Some(updated_at);
            }
            Source::Custom => unreachable!(),
        }
        Ok(())
    }

    pub async fn sync(&mut self) -> Result<[bool; 2]> {
        // Static, unauthenticated GETs only; no model, gateway or call data enters the request.
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        const LITE_URL: &str = "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
        let (models, lite) = tokio::join!(
            download(&client, "https://models.dev/api.json"),
            download(&client, LITE_URL)
        );
        let now = chrono::Utc::now().timestamp_millis();
        Ok(
            [(Source::ModelsDev, models), (Source::LiteLLM, lite)].map(|(source, result)| {
                result
                    .and_then(|data| self.update(source, &data, now))
                    .is_ok()
            }),
        )
    }
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Value> {
    let mut response = client.get(url).send().await?.error_for_status()?;
    if !response.status().is_success() {
        return Err(Error::Provider("unexpected catalog status".into()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 32 * 1024 * 1024 {
            return Err(Error::Provider("oversized catalog".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn priority_units_and_unknown_cache() {
        let mut catalog = Catalog::default();
        catalog.update(Source::LiteLLM, &json!({"model":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000007},"free":{"input_cost_per_token":0,"output_cost_per_token":0}}), 10).unwrap();
        assert_eq!(
            catalog
                .resolve_call("", "model", [1, 0, 0, 1], None)
                .unwrap()
                .rates[0],
            Some(3.0)
        );
        catalog.update(Source::ModelsDev, &json!({"vendor":{"models":{"model":{"cost":{"input":1,"output":2,"cache_read":0.25}}}}}), 20).unwrap();
        assert!(catalog.update(Source::ModelsDev, &json!({}), 30).is_err());
        let rate = catalog
            .resolve_call("", "model", [1, 0, 0, 1], None)
            .unwrap();
        assert_eq!(rate.updated_at, 20);
        assert_eq!(rate.estimate([1000000, 1000000, 0, 1000000]), Some(3.25));
        assert_eq!(rate.estimate([0, 0, 5, 0]), None);
        assert_eq!(
            catalog
                .resolve_call("", "free", [1, 0, 0, 2], None)
                .unwrap()
                .estimate([1, 0, 0, 2]),
            Some(0.0)
        );
        assert!(catalog
            .resolve_call("", "not-model", [1, 0, 0, 1], None)
            .is_none());
    }

    #[test]
    fn resolves_primary_origin_and_falls_back_for_missing_cache_rate() {
        let mut catalog = Catalog::default();
        catalog
            .update(
                Source::ModelsDev,
                &json!({
                    "openai":{"models":{"same":{"cost":{"input":1,"output":3}}}},
                    "other":{"models":{"same":{"cost":{"input":4,"output":5}}}}
                }),
                10,
            )
            .unwrap();
        assert!(catalog
            .resolve_call("http://127.0.0.1", "same", [1, 0, 0, 1], None)
            .is_none());
        let custom = Some((TokenPricingSettings::default(), 20));
        assert_eq!(
            catalog
                .resolve_call("", "other/same", [1, 0, 0, 1], custom)
                .unwrap()
                .rates[0],
            Some(4.0)
        );
        assert_eq!(
            catalog
                .resolve_call("", "unknown", [1, 0, 0, 1], custom)
                .unwrap()
                .updated_at,
            20
        );
        catalog.update(Source::LiteLLM,&json!({"same":{"input_cost_per_token":0.000002,"output_cost_per_token":0.000003,"cache_read_input_token_cost":0.000001}}),30).unwrap();
        let restored: Catalog =
            serde_json::from_str(&serde_json::to_string(&catalog).unwrap()).unwrap();
        assert_eq!(
            restored
                .resolve_call("https://api.openai.com", "same", [1, 0, 0, 1], custom)
                .unwrap()
                .updated_at,
            10
        );
        assert_eq!(
            restored
                .resolve_call("https://api.openai.com", "same", [1, 1, 0, 1], custom)
                .unwrap()
                .updated_at,
            30
        );
    }

    #[tokio::test]
    async fn public_catalog_request_is_an_unauthenticated_get_without_local_parameters() {
        use axum::{
            http::{HeaderMap, Uri},
            routing::get,
            Json, Router,
        };
        let app = Router::new().route(
            "/prices",
            get(|uri: Uri, headers: HeaderMap| async move {
                assert!(uri.query().is_none());
                assert!(!headers.contains_key("authorization"));
                assert!(!headers.contains_key("cookie"));
                Json(json!({"vendor":{"models":{"m":{"cost":{"input":1,"output":2}}}}}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/prices", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let data = download(&client, &url).await.unwrap();
        let mut catalog = Catalog::default();
        catalog.update(Source::ModelsDev, &data, 10).unwrap();
        assert_eq!(
            catalog
                .resolve_call("", "m", [1, 0, 0, 1], None)
                .unwrap()
                .updated_at,
            10
        );
    }
}
