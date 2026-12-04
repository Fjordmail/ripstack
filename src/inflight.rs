//! Per-(IP, language) locks, so concurrent requests for the same uncached IP
//! make a single ipstack call: the first request fetches while the others
//! wait, then find its result in the cache.
//!
//! The locks only cover this process. Several replicas can still each fetch
//! the same IP once.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type Key = (IpAddr, String);

#[derive(Default)]
pub struct KeyedLocks {
    // Weak references: a lock disappears once no request holds or awaits it.
    locks: Mutex<HashMap<Key, Weak<AsyncMutex<()>>>>,
}

impl KeyedLocks {
    /// Locks every IP for `language`, released when the guards are dropped.
    ///
    /// Locks are taken in sorted order, so requests with overlapping IP sets
    /// (bulk lookups) cannot deadlock each other.
    pub async fn lock_all(&self, language: &str, ips: &[IpAddr]) -> Vec<OwnedMutexGuard<()>> {
        let mut sorted = ips.to_vec();
        sorted.sort_unstable();
        sorted.dedup();

        let mutexes: Vec<Arc<AsyncMutex<()>>> = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            locks.retain(|_, lock| lock.strong_count() > 0);
            sorted
                .into_iter()
                .map(|ip| {
                    let key = (ip, language.to_owned());
                    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
                        return lock;
                    }
                    let lock = Arc::new(AsyncMutex::new(()));
                    locks.insert(key, Arc::downgrade(&lock));
                    lock
                })
                .collect()
        };

        let mut guards = Vec::with_capacity(mutexes.len());
        for mutex in mutexes {
            guards.push(mutex.lock_owned().await);
        }
        guards
    }

    #[cfg(test)]
    fn live(&self) -> usize {
        let locks = self.locks.lock().unwrap();
        locks
            .values()
            .filter(|lock| lock.strong_count() > 0)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|ip| ip.parse().unwrap()).collect()
    }

    #[tokio::test]
    async fn same_key_waits_other_keys_do_not() {
        let locks = Arc::new(KeyedLocks::default());
        let held = locks.lock_all("en", &ips(&["1.1.1.1"])).await;

        // Another IP, or the same IP in another language: not blocked.
        tokio::time::timeout(
            Duration::from_millis(50),
            locks.lock_all("en", &ips(&["2.2.2.2"])),
        )
        .await
        .expect("different IP should not wait");
        tokio::time::timeout(
            Duration::from_millis(50),
            locks.lock_all("de", &ips(&["1.1.1.1"])),
        )
        .await
        .expect("different language should not wait");

        // Same IP: blocked until the first guard is dropped.
        let waiter = {
            let locks = Arc::clone(&locks);
            tokio::spawn(async move { locks.lock_all("en", &ips(&["1.1.1.1"])).await.len() })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        drop(held);
        assert_eq!(waiter.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn overlapping_sets_do_not_deadlock() {
        let locks = Arc::new(KeyedLocks::default());
        let mut tasks = Vec::new();
        for i in 0..50 {
            let locks = Arc::clone(&locks);
            // Each set shares IPs with the next, listed in different orders.
            let set = if i % 2 == 0 {
                ips(&["1.1.1.1", "2.2.2.2", "3.3.3.3"])
            } else {
                ips(&["3.3.3.3", "2.2.2.2", "1.1.1.1"])
            };
            tasks.push(tokio::spawn(async move {
                let _guards = locks.lock_all("en", &set).await;
                tokio::task::yield_now().await;
            }));
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            for task in tasks {
                task.await.unwrap();
            }
        })
        .await
        .expect("deadlock");
    }

    #[tokio::test]
    async fn locks_are_cleaned_up() {
        let locks = KeyedLocks::default();
        let guards = locks
            .lock_all("en", &ips(&["1.1.1.1", "2.2.2.2", "1.1.1.1"]))
            .await;
        assert_eq!(guards.len(), 2);
        assert_eq!(locks.live(), 2);
        drop(guards);
        assert_eq!(locks.live(), 0);
        let _ = locks.lock_all("en", &ips(&["3.3.3.3"])).await;
        assert_eq!(locks.locks.lock().unwrap().len(), 1);
    }
}
