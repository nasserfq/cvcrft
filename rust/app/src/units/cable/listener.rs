//! Solid Cable's listener (`ActionCable::SubscriptionAdapter::SolidCable::Listener`, 3.0.12), one
//! per front door as Rails has one per Puma process: a subscriber starts at the newest row's id
//! (`add_channel`), and every `POLLING_INTERVAL` the rows past the listener's last id for the
//! subscribed channels' hashes are read in id order (`broadcast_messages`); each goes to the
//! subscribers of its channel (exact name) that have not had it, and moves the last id on. The
//! polling task runs while someone is subscribed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::mpsc::UnboundedSender;

use crate::effects::solid_cable;

/// config/cable.yml's `polling_interval: 0.1.seconds`.
const POLLING_INTERVAL: Duration = Duration::from_millis(100);

/// A row for one subscription: its identifier and the payload as broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub identifier: Arc<str>,
    pub payload: String,
}

pub struct Listener {
    pool: PgPool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// `last_id`: unset until the first poll, which starts at the newest row.
    last_id: Option<i64>,
    next: u64,
    subscribers: HashMap<u64, Subscriber>,
    polling: bool,
}

struct Subscriber {
    channel: String,
    /// The channel's last id: rows up to it are not delivered.
    after: i64,
    identifier: Arc<str>,
    to: UnboundedSender<Delivery>,
}

/// One subscription; dropping it unsubscribes (`stop_all_streams`).
pub struct Subscription {
    listener: Arc<Listener>,
    key: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.listener.lock().subscribers.remove(&self.key);
    }
}

impl Listener {
    pub fn new(pool: PgPool) -> Arc<Self> {
        Arc::new(Self {
            pool,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `pubsub.subscribe(channel, ...)`: rows broadcast on `channel` from now on go to `to`,
    /// marked with `identifier`. Returns once subscribed, as Rails confirms then.
    pub async fn subscribe(
        self: &Arc<Self>,
        channel: String,
        identifier: Arc<str>,
        to: UnboundedSender<Delivery>,
    ) -> Result<Subscription, sqlx::Error> {
        let after = solid_cable::last_id(&self.pool).await?;
        let mut state = self.lock();
        let key = state.next;
        state.next += 1;
        state.subscribers.insert(
            key,
            Subscriber {
                channel,
                after,
                identifier,
                to,
            },
        );
        if !state.polling {
            state.polling = true;
            tokio::spawn(self.clone().poll());
        }
        Ok(Subscription {
            listener: self.clone(),
            key,
        })
    }

    async fn poll(self: Arc<Self>) {
        loop {
            let (channels, last_id) = {
                let mut state = self.lock();
                if state.subscribers.is_empty() {
                    state.polling = false;
                    return;
                }
                let mut channels: Vec<String> = state
                    .subscribers
                    .values()
                    .map(|s| s.channel.clone())
                    .collect();
                channels.sort();
                channels.dedup();
                (channels, state.last_id)
            };
            if let Err(why) = self.broadcast(&channels, last_id).await {
                eprintln!("front door: {}: polling Solid Cable: {why}", super::SWITCH);
            }
            tokio::time::sleep(POLLING_INTERVAL).await;
        }
    }

    /// `broadcast_messages`.
    async fn broadcast(
        &self,
        channels: &[String],
        last_id: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        let last_id = match last_id {
            Some(id) => id,
            None => {
                let id = solid_cable::last_id(&self.pool).await?;
                self.lock().last_id.get_or_insert(id);
                id
            }
        };
        let rows = solid_cable::since(&self.pool, channels, last_id).await?;
        let mut state = self.lock();
        for row in rows {
            for subscriber in state.subscribers.values_mut() {
                if subscriber.channel == row.channel && subscriber.after < row.id {
                    subscriber.after = row.id;
                    let _ = subscriber.to.send(Delivery {
                        identifier: subscriber.identifier.clone(),
                        payload: row.payload.clone(),
                    });
                }
            }
            state.last_id = Some(row.id);
        }
        Ok(())
    }
}
