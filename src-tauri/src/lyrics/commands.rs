use super::models::{TrackMetadataInput, UnifiedLyrics};
use super::provider::LyricsRegistry;
use super::service::LyricsService;
use crate::db::Db;
use crate::error::{AppError, AppResult};
use tokio::sync::{watch, RwLock};

pub(crate) struct LyricsState {
    service: RwLock<Option<LyricsService>>,
    stopping: watch::Sender<bool>,
}

impl LyricsState {
    pub(crate) fn new(db: Db, client: reqwest::Client) -> Self {
        // Unreadable provider preferences must leave playback and offline lyrics available.
        let registry = LyricsRegistry::from_settings(&db).unwrap_or_else(|_| LyricsRegistry::new());
        Self {
            service: RwLock::new(Some(LyricsService::new(db, client, registry))),
            stopping: watch::Sender::new(false),
        }
    }

    async fn resolve(&self, metadata: &TrackMetadataInput) -> AppResult<Option<UnifiedLyrics>> {
        let mut stopping = self.stopping.subscribe();
        let guard = self.service.read().await;
        let cancelled = || AppError::Network("lyrics lookup cancelled".into());
        let service = guard.as_ref().ok_or_else(cancelled)?;
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stop| *stop) => Err(cancelled()),
            result = service.resolve(metadata) => result,
        }
    }

    pub(crate) async fn shutdown(&self) {
        // Drop active resolutions before taking sole ownership to drain the worker pools.
        self.stopping.send_replace(true);
        let service = self.service.write().await.take();
        if let Some(service) = service {
            service.shutdown().await;
        }
    }
}

#[tauri::command]
pub(crate) async fn lyrics_get(
    state: tauri::State<'_, LyricsState>,
    metadata: TrackMetadataInput,
) -> AppResult<Option<UnifiedLyrics>> {
    state.resolve(&metadata).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::{cache, matching, models::MatchConfidence, models::SyncLevel};

    #[tokio::test]
    async fn managed_lyrics_resolve_offline_metadata_and_stop_on_exit() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        let db = Db::new(conn);
        crate::settings::write(&db, "lyrics.enabled", &false).unwrap();
        let state = LyricsState::new(db.clone(), reqwest::Client::new());
        let input: TrackMetadataInput = serde_json::from_value(serde_json::json!({
            "title": "Test Song", "artist": "Artist", "album": null,
            "durationMs": 123456, "isrc": null, "version": null
        }))
        .unwrap();
        assert_eq!(state.resolve(&input).await.unwrap(), None);
        let fingerprint = matching::build_fingerprint(&input);
        let hash = matching::fingerprint_hash(&fingerprint);
        let lyrics = UnifiedLyrics {
            fingerprint,
            provider: "lrclib".into(),
            provider_track_id: Some("123".into()),
            sync_level: SyncLevel::None,
            match_confidence: MatchConfidence::TitleArtistDuration,
            matching_method: "test".into(),
            plain: Some("Offline lyrics".into()),
            lines: vec![],
            instrumental: false,
            language: None,
            attribution: Some("LRCLIB".into()),
            fetched_at: 1,
            ttl_seconds: None,
        };
        cache::write_cache(&db, &hash, "lrclib", &lyrics, None).unwrap();
        let resolved = state.resolve(&input).await.unwrap().unwrap();
        assert_eq!(resolved, lyrics);
        let json = serde_json::to_value(resolved).unwrap();
        assert_eq!(json["fingerprint"]["durationMs"], 123456);
        assert_eq!(json["syncLevel"], "none");
        state.shutdown().await;
        assert!(matches!(
            state.resolve(&input).await,
            Err(AppError::Network(_))
        ));
    }
}
