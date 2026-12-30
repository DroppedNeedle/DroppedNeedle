//! Per-root activity gate coordinating scans, publishes, and the folder watcher.
//!
//! Activity on one library root never blocks unrelated roots: scans and
//! publishes acquire RAII guards for their target roots and release them
//! automatically on drop.

use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Default)]
struct RootCounts {
    scanning: usize,
    publishing: usize,
}

/// Per-root activity tracker coordinating scans, publishes, and the folder
/// watcher so activity on one root never blocks unrelated roots.
#[derive(Debug, Clone, Default)]
pub struct RootActivityGate {
    inner: Arc<std::sync::Mutex<HashMap<String, RootCounts>>>,
}

/// RAII guard decrementing `publishing` counts for a bundle's roots on drop.
pub struct PublishRootGuard {
    gate: RootActivityGate,
    roots: Vec<String>,
}

/// RAII guard decrementing `scanning` counts for a scan's roots on drop.
pub struct ScanRootGuard {
    gate: RootActivityGate,
    roots: Vec<String>,
}

impl RootActivityGate {
    /// Create an empty activity gate.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark `roots` as actively publishing until the returned guard drops.
    pub fn enter_publish(&self, roots: impl IntoIterator<Item = String>) -> PublishRootGuard {
        let mut unique: Vec<String> = roots.into_iter().collect();
        unique.sort();
        unique.dedup();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &unique {
            map.entry(root.clone()).or_default().publishing += 1;
        }
        PublishRootGuard {
            gate: self.clone(),
            roots: unique,
        }
    }

    /// Mark `roots` as actively scanning until the returned guard drops.
    pub fn enter_scan(&self, roots: impl IntoIterator<Item = String>) -> ScanRootGuard {
        let mut unique: Vec<String> = roots.into_iter().collect();
        unique.sort();
        unique.dedup();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &unique {
            map.entry(root.clone()).or_default().scanning += 1;
        }
        ScanRootGuard {
            gate: self.clone(),
            roots: unique,
        }
    }

    /// True if any root in `roots` is currently being scanned.
    pub fn is_scanning_any(&self, roots: &[String]) -> bool {
        let map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        roots
            .iter()
            .any(|root| map.get(root).is_some_and(|counts| counts.scanning > 0))
    }

    /// True if `root_id` currently has an active publish bundle.
    pub fn is_publishing(&self, root_id: &str) -> bool {
        let map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.get(root_id).is_some_and(|counts| counts.publishing > 0)
    }
}

impl Drop for PublishRootGuard {
    fn drop(&mut self) {
        let mut map = self
            .gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &self.roots {
            if let Some(counts) = map.get_mut(root) {
                counts.publishing = counts.publishing.saturating_sub(1);
                if counts.scanning == 0 && counts.publishing == 0 {
                    map.remove(root);
                }
            }
        }
    }
}

impl Drop for ScanRootGuard {
    fn drop(&mut self) {
        let mut map = self
            .gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &self.roots {
            if let Some(counts) = map.get_mut(root) {
                counts.scanning = counts.scanning.saturating_sub(1);
                if counts.scanning == 0 && counts.publishing == 0 {
                    map.remove(root);
                }
            }
        }
    }
}
