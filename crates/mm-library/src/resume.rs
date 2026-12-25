//! Multi-bucket resume storage in the `kv` table (M5-08).
//!
//! All buckets live in one JSON map under `resume:buckets:v1`. With at most
//! 500 buckets the payload stays well under ~200 KiB and every write is atomic.
//! Pure threshold/expiry rules live in the app layer; this module only owns
//! persistence and the 500-bucket cap.

use std::collections::BTreeMap;

use mm_core::{MError, Result};
use serde::{Deserialize, Serialize};

use crate::library::Library;

/// Key in the `kv` table holding the bucket map.
pub const RESUME_BUCKETS_KV_KEY: &str = "resume:buckets:v1";
/// Maximum number of context buckets kept; oldest `updated_at` is evicted first.
pub const MAX_RESUME_BUCKETS: usize = 500;

/// One saved resume position for a listening context (album, playlist, artist…).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeBucket {
    /// Context storage key (unique identity of the bucket).
    pub context_key: String,
    /// Human-readable label for the context (album/playlist/artist name).
    pub display_name: String,
    /// Stable track identifier (db id string, cue key, or online track hash/id).
    pub track_id_or_key: String,
    /// Index of the track inside the context's track list.
    pub track_index_in_context: usize,
    /// Resume playback position in milliseconds (already rewound by the tracker).
    pub position_ms: u64,
    /// Last update time, unix seconds.
    pub updated_at: i64,
    /// Account scope for online contexts; empty string for local/anonymous.
    pub account_scope: String,
}

fn read_map(lib: &Library) -> Result<BTreeMap<String, ResumeBucket>> {
    let Some(raw) = lib.kv_get(RESUME_BUCKETS_KV_KEY)? else {
        return Ok(BTreeMap::new());
    };
    // Corrupt JSON falls back to an empty table rather than failing playback.
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

fn write_map(lib: &mut Library, map: &BTreeMap<String, ResumeBucket>) -> Result<()> {
    if map.is_empty() {
        lib.kv_delete(RESUME_BUCKETS_KV_KEY)?;
        return Ok(());
    }
    let json = serde_json::to_string(map)
        .map_err(|err| MError::Config(format!("续播记录序列化失败: {err}")))?;
    lib.kv_set(RESUME_BUCKETS_KV_KEY, &json)
}

impl Library {
    /// Read all resume buckets, most recently updated first.
    pub fn get_resume_buckets(&self) -> Result<Vec<ResumeBucket>> {
        let map = read_map(self)?;
        let mut buckets: Vec<ResumeBucket> = map.into_values().collect();
        buckets.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.context_key.cmp(&b.context_key))
        });
        Ok(buckets)
    }

    /// Insert or update one bucket (keyed by `bucket.context_key`), evicting the
    /// oldest entries when the store exceeds `MAX_RESUME_BUCKETS`.
    pub fn save_resume_bucket(&mut self, bucket: &ResumeBucket) -> Result<()> {
        let mut map = read_map(self)?;
        map.insert(bucket.context_key.clone(), bucket.clone());
        while map.len() > MAX_RESUME_BUCKETS {
            let oldest_key = map
                .iter()
                .min_by(|(ka, a), (kb, b)| a.updated_at.cmp(&b.updated_at).then_with(|| ka.cmp(kb)))
                .map(|(k, _)| k.clone());
            match oldest_key {
                Some(key) => {
                    map.remove(&key);
                }
                None => break,
            }
        }
        write_map(self, &map)
    }

    /// Delete one bucket by its context storage key. Missing keys are a no-op.
    pub fn delete_resume_bucket(&mut self, context_storage_key: &str) -> Result<()> {
        let mut map = read_map(self)?;
        if map.remove(context_storage_key).is_some() {
            write_map(self, &map)?;
        }
        Ok(())
    }
}
