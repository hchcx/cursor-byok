//! Selects credentials and holds each in-flight slot until its request ends.

use std::{
    collections::HashMap,
    future::pending,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{model::ModelConfig, Error, Result};

const AFFINITY_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_AFFINITIES_PER_MODEL: usize = 512;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(5);

type Fingerprint = [u8; 32];

/// Shared by the model router and native HTTP forwarding within one process.
#[derive(Clone, Default)]
pub struct ModelKeyPool {
    models: Arc<Mutex<HashMap<String, Arc<ModelSlots>>>>,
}

#[derive(Default)]
struct ModelSlots {
    state: Mutex<ModelState>,
    changed: Notify,
}

#[derive(Default)]
struct ModelState {
    lanes: HashMap<Fingerprint, KeyLane>,
    affinity: HashMap<Fingerprint, (Fingerprint, Instant)>,
    next: usize,
}

#[derive(Default)]
struct KeyLane {
    active: u32,
    cooldown: Option<(Instant, Duration)>,
}

impl KeyLane {
    fn remaining_cooldown(&self, now: Instant) -> Option<Duration> {
        let (started, delay) = self.cooldown?;
        let remaining = delay.saturating_sub(now.saturating_duration_since(started));
        (!remaining.is_zero()).then_some(remaining)
    }
}

pub(crate) struct KeyLease {
    api_key: String,
    protected_values: Vec<String>,
    slot: Option<Slot>,
}

struct Slot {
    model: Arc<ModelSlots>,
    key: Fingerprint,
    conversation: Option<Fingerprint>,
}

enum Selection {
    Ready(usize),
    Busy(Option<Duration>),
    Cooling(Duration),
}

impl ModelKeyPool {
    pub(crate) async fn acquire(
        &self,
        model: &ModelConfig,
        conversation_id: Option<&str>,
        cancellation: &CancellationToken,
    ) -> Result<Option<KeyLease>> {
        let keys: Vec<_> = std::iter::once(model.api_key.as_str())
            .chain(model.backup_api_keys().iter().map(String::as_str))
            .collect();
        let mut lease = self
            .acquire_from(
                model.provider_id.as_deref().unwrap_or(&model.model_hash),
                &keys,
                model.max_concurrency_per_key,
                conversation_id,
                cancellation,
            )
            .await?;
        if let Some(lease) = &mut lease {
            if let Some(headers) = model.custom_headers.as_object() {
                lease.protected_values.extend(
                    headers
                        .values()
                        .filter_map(|v| v.as_str())
                        .map(str::to_owned),
                );
            }
            if let Ok(url) = url::Url::parse(&model.base_url) {
                lease.protected_values.push(model.base_url.clone());
                lease
                    .protected_values
                    .extend(url.query_pairs().map(|(_, value)| value.into_owned()));
                if let Some(password) = url.password() {
                    lease.protected_values.push(password.into());
                }
            }
        }
        Ok(lease)
    }

    async fn acquire_from(
        &self,
        model_hash: &str,
        keys: &[&str],
        limit: u32,
        conversation_id: Option<&str>,
        cancellation: &CancellationToken,
    ) -> Result<Option<KeyLease>> {
        if cancellation.is_cancelled() {
            return Ok(None);
        }
        if let [key] = keys {
            if limit == 0 {
                return Ok(Some(KeyLease {
                    api_key: (*key).to_owned(),
                    protected_values: Vec::new(),
                    slot: None,
                }));
            }
        }
        if keys.is_empty() {
            return Err(Error::Config("model has no API key".into()));
        }
        let model = self
            .models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(model_hash.to_owned())
            .or_default()
            .clone();
        let candidates: Vec<_> = keys.iter().map(|key| fingerprint(key)).collect();
        let conversation = conversation_id.filter(|id| !id.is_empty()).map(fingerprint);
        loop {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            // Register before inspecting the slots so a concurrent release cannot be missed.
            let changed = model.changed.notified();
            let selection = model
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .select(&candidates, limit, conversation);
            match selection {
                Selection::Ready(index) => {
                    return Ok(Some(KeyLease {
                        api_key: keys[index].to_owned(),
                        protected_values: Vec::new(),
                        slot: Some(Slot {
                            model: model.clone(),
                            key: candidates[index],
                            conversation,
                        }),
                    }));
                }
                Selection::Cooling(wait) => {
                    return Err(Error::ProviderRateLimited {
                        message:
                            "429 Too Many Requests: all configured model API keys are cooling down"
                                .into(),
                        retry_after: Some(wait),
                    });
                }
                Selection::Busy(next_cooldown) => {
                    // This loop only waits for local capacity. No upstream request has been sent.
                    tokio::select! {
                        _ = cancellation.cancelled() => return Ok(None),
                        _ = changed => {},
                        _ = wait_for_cooldown(next_cooldown) => {},
                    }
                }
            }
        }
    }
}

impl ModelState {
    fn select(
        &mut self,
        candidates: &[Fingerprint],
        limit: u32,
        conversation: Option<Fingerprint>,
    ) -> Selection {
        let now = Instant::now();
        self.lanes
            .retain(|key, lane| lane.active > 0 || candidates.contains(key));
        let preferred = conversation
            .and_then(|id| self.affinity.get(&id))
            .filter(|(_, last_success)| now.saturating_duration_since(*last_success) < AFFINITY_TTL)
            .and_then(|(key, _)| candidates.iter().position(|candidate| candidate == key));
        let size = candidates.len();
        let start = self.next;
        let order = preferred.into_iter().chain(
            (0..size)
                .map(|offset| (start + offset) % size)
                .filter(|index| Some(*index) != preferred),
        );
        let mut busy = false;
        let mut earliest_cooldown: Option<Duration> = None;
        for index in order {
            let lane = self.lanes.entry(candidates[index]).or_default();
            if let Some(wait) = lane.remaining_cooldown(now) {
                earliest_cooldown =
                    Some(earliest_cooldown.map_or(wait, |earliest| earliest.min(wait)));
            } else if limit != 0 && lane.active >= limit {
                busy = true;
            } else {
                lane.active += 1;
                if Some(index) != preferred {
                    self.next = (index + 1) % size;
                }
                return Selection::Ready(index);
            }
        }
        if let Some(wait) = earliest_cooldown.filter(|_| !busy) {
            Selection::Cooling(wait)
        } else {
            Selection::Busy(earliest_cooldown)
        }
    }
}

impl KeyLease {
    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn is_managed(&self) -> bool {
        self.slot.is_some()
    }

    pub(crate) fn succeeded(&self) {
        let Some(slot) = &self.slot else { return };
        let Some(conversation) = slot.conversation else {
            return;
        };
        let now = Instant::now();
        let mut state = slot
            .model
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state
            .lanes
            .get(&slot.key)
            .and_then(|lane| lane.remaining_cooldown(now))
            .is_some()
        {
            return;
        }
        state.affinity.retain(|_, (_, last_success)| {
            now.saturating_duration_since(*last_success) < AFFINITY_TTL
        });
        state.affinity.insert(conversation, (slot.key, now));
        if state.affinity.len() > MAX_AFFINITIES_PER_MODEL {
            let oldest = state
                .affinity
                .iter()
                .min_by_key(|(_, (_, since))| *since)
                .map(|(id, _)| *id);
            if let Some(oldest) = oldest {
                state.affinity.remove(&oldest);
            }
        }
    }

    pub(crate) fn rate_limited(&self, retry_after: Option<Duration>) {
        let Some(slot) = &self.slot else { return };
        let now = Instant::now();
        let mut state = slot
            .model
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let lane = state.lanes.entry(slot.key).or_default();
        let wait = retry_after
            .unwrap_or(DEFAULT_COOLDOWN)
            .max(lane.remaining_cooldown(now).unwrap_or_default());
        lane.cooldown = Some((now, wait));
        if let Some(conversation) = slot.conversation {
            if state
                .affinity
                .get(&conversation)
                .is_some_and(|(key, _)| *key == slot.key)
            {
                state.affinity.remove(&conversation);
            }
        }
        drop(state);
        slot.model.changed.notify_waiters();
    }

    pub(crate) fn redact(&self, mut message: String) -> String {
        for secret in std::iter::once(&self.api_key).chain(&self.protected_values) {
            if !secret.is_empty() && message.contains(secret) {
                message = message.replace(secret, "[redacted]");
            }
        }
        message
    }

    pub(crate) fn redact_error(&self, error: Error) -> Error {
        match error {
            Error::Provider(message) => Error::Provider(self.redact(message)),
            Error::ProviderRateLimited {
                message,
                retry_after,
            } => Error::ProviderRateLimited {
                message: self.redact(message),
                retry_after,
            },
            Error::ProviderRejected(mut rejection) => {
                rejection.message = self.redact(rejection.message);
                Error::ProviderRejected(rejection)
            }
            error => error,
        }
    }
}

impl Drop for KeyLease {
    fn drop(&mut self) {
        let Some(slot) = &self.slot else { return };
        if let Some(lane) = slot
            .model
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lanes
            .get_mut(&slot.key)
        {
            lane.active -= 1;
        }
        slot.model.changed.notify_waiters();
    }
}

fn fingerprint(value: &str) -> Fingerprint {
    Sha256::digest(value.as_bytes()).into()
}

async fn wait_for_cooldown(delay: Option<Duration>) {
    if let Some(deadline) = delay.and_then(|wait| tokio::time::Instant::now().checked_add(wait)) {
        tokio::time::sleep_until(deadline).await;
    } else {
        pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rotates_new_conversations_and_reuses_the_last_successful_key() {
        let pool = ModelKeyPool::default();
        let token = CancellationToken::new();
        let keys = ["primary", "backup"];
        let first = pool
            .acquire_from("model", &keys, 0, Some("first"), &token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.api_key(), "primary");
        first.succeeded();
        drop(first);
        let second = pool
            .acquire_from("model", &keys, 0, Some("second"), &token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.api_key(), "backup");
        second.succeeded();
        drop(second);
        let resumed = pool
            .acquire_from("model", &keys, 0, Some("second"), &token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.api_key(), "backup");
    }

    #[tokio::test]
    async fn waiters_observe_cancellation_and_slot_release() {
        let pool = ModelKeyPool::default();
        let token = CancellationToken::new();
        let keys = ["primary", "backup"];
        let held = pool
            .acquire_from("model", &keys, 1, None, &token)
            .await
            .unwrap()
            .unwrap();
        let other = tokio::time::timeout(
            Duration::from_secs(1),
            pool.acquire_from("model", &keys, 1, None, &token),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(held.api_key(), "primary");
        assert_eq!(other.api_key(), "backup");
        let cancelled = CancellationToken::new();
        let waiting = pool.acquire_from("model", &keys, 1, None, &cancelled);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(waiting.as_mut()).is_pending());
        cancelled.cancel();
        assert!(waiting.await.unwrap().is_none());

        let waiting = pool.acquire_from("model", &keys, 1, None, &token);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(waiting.as_mut()).is_pending());
        drop(held);
        let lease = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(lease.api_key(), "primary");
    }

    #[tokio::test]
    async fn a_rate_limited_key_does_not_cool_down_other_keys() {
        let pool = ModelKeyPool::default();
        let token = CancellationToken::new();
        let keys = ["primary", "backup"];
        let first = pool
            .acquire_from("model", &keys, 0, Some("same"), &token)
            .await
            .unwrap()
            .unwrap();
        first.succeeded();
        first.rate_limited(Some(Duration::from_secs(600)));
        drop(first);
        let next = pool
            .acquire_from("model", &keys, 0, Some("same"), &token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.api_key(), "backup");
        next.rate_limited(Some(Duration::from_secs(600)));
        drop(next);
        assert!(matches!(
            pool.acquire_from("model", &keys, 0, None, &token).await,
            Err(Error::ProviderRateLimited { retry_after: Some(wait), .. }) if !wait.is_zero()
        ));
    }
}
