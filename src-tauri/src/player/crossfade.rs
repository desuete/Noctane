use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

use super::engine::Engine;
use super::protocol::{Status, Target};
use super::CachedUseTracker;
use super::PlaybackSelection;
use crate::settings::{AudioQuality, AudioSettings};

const STEP: Duration = Duration::from_millis(25);

pub(super) struct Crossfade {
    primary: Arc<Engine>,
    secondary_tracker: Option<CachedUseTracker>,
    decks: Mutex<Decks>,
}

struct Decks {
    active: Arc<Engine>,
    secondary: Option<Arc<Engine>>,
    prepared: Option<Prepared>,
    fade: Option<Fade>,
    volume: f64,
    muted: bool,
    paused: bool,
    last_stage_sequence: u64,
    client: Option<u64>,
}

#[derive(Clone)]
struct Prepared {
    id: String,
    from: String,
    deck: Arc<Engine>,
    generation: u64,
    duration: Option<f64>,
    quality: AudioQuality,
}

struct Fade {
    id: String,
    outgoing: Arc<Engine>,
    from: String,
    duration: Duration,
    elapsed: Duration,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedTrack {
    pub generation: u64,
    pub duration_ms: u64,
}

pub(super) struct Source {
    pub target: Target,
    pub headers: Vec<(String, String)>,
    pub cached_blob: Option<PathBuf>,
    pub quality: AudioQuality,
}

impl Crossfade {
    pub fn new(primary: Arc<Engine>, secondary_tracker: Option<CachedUseTracker>) -> Self {
        Self {
            secondary_tracker,
            decks: Mutex::new(Decks {
                active: primary.clone(),
                secondary: None,
                prepared: None,
                fade: None,
                volume: 1.0,
                muted: false,
                paused: false,
                last_stage_sequence: 0,
                client: None,
            }),
            primary,
        }
    }

    pub async fn register_client(&self) -> u64 {
        let mut decks = self.decks.lock().await;
        let client = self.primary.register_playback_client();
        decks.client = Some(client);
        decks.last_stage_sequence = 0;
        decks.cancel_preparation().await;
        client
    }

    pub async fn reserve(
        &self,
        selection: Option<PlaybackSelection>,
        volume: f64,
    ) -> Result<(Arc<Engine>, u64), String> {
        let mut decks = self.decks.lock().await;
        let generation = self
            .primary
            .admit_selection(selection, || decks.active.reserve_playback())
            .map_err(|error| error.to_string())?;
        decks.cancel_preparation().await;
        decks.finish_fade(false).await;
        decks.paused = false;
        decks.volume = volume;
        Ok((decks.active.clone(), generation))
    }

    pub async fn stage(
        &self,
        source: Source,
        id: String,
        from: String,
        order: PlaybackSelection,
    ) -> Result<Option<PreparedTrack>, String> {
        let (deck, generation) = {
            let mut decks = self.decks.lock().await;
            if decks.client != Some(order.client_id)
                || order.sequence <= decks.last_stage_sequence
                || decks.active.clock(&from).is_none()
                || decks.fade.is_some()
            {
                return Ok(None);
            }
            decks.last_stage_sequence = order.sequence;
            decks.cancel_preparation().await;
            let deck = if Arc::ptr_eq(&decks.active, &self.primary) {
                decks
                    .secondary
                    .get_or_insert_with(|| {
                        Arc::new(self.primary.sibling(self.secondary_tracker.clone()))
                    })
                    .clone()
            } else {
                self.primary.clone()
            };
            let generation = deck.reserve_playback();
            decks.prepared = Some(Prepared {
                id: id.clone(),
                from,
                deck: deck.clone(),
                generation,
                duration: None,
                quality: source.quality,
            });
            (deck, generation)
        };
        let result = tokio::time::timeout(
            Duration::from_secs(14),
            deck.prepare_crossfade(generation, source, &id),
        )
        .await
        .unwrap_or_else(|_| Err("Timed out preparing the next track".into()));

        let mut decks = self.decks.lock().await;
        let Some(prepared) = decks.prepared.as_mut().filter(|prepared| prepared.id == id) else {
            return Ok(None);
        };
        match result {
            Ok(duration) => {
                prepared.duration = Some(duration);
                Ok(Some(PreparedTrack {
                    generation,
                    duration_ms: (duration * 1000.0).round() as u64,
                }))
            }
            Err(error) => {
                decks.cancel_preparation().await;
                Err(error)
            }
        }
    }

    pub async fn cancel(&self, id: &str, order: PlaybackSelection) -> bool {
        let mut decks = self.decks.lock().await;
        if decks.client != Some(order.client_id) {
            return false;
        }
        decks.last_stage_sequence = decks.last_stage_sequence.max(order.sequence);
        if decks
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.id == id)
        {
            decks.cancel_preparation().await;
            return true;
        }
        // The WebView can invalidate a candidate while the start command is returning.
        if decks
            .fade
            .as_ref()
            .is_some_and(|fade| fade.id == id && fade.outgoing.clock(&fade.from).is_some())
        {
            let fade = decks.fade.take().expect("checked above");
            let discarded = std::mem::replace(&mut decks.active, fade.outgoing);
            if let Err(error) = discarded.stop_deck().await {
                eprintln!("[noctane:player] Could not stop the discarded crossfade: {error}");
            }
            if let Err(error) = decks.active.set_volume(decks.volume).await {
                eprintln!("[noctane:player] Could not restore playback volume: {error}");
            }
            return true;
        }
        false
    }

    pub async fn start(
        self: &Arc<Self>,
        id: &str,
        seconds: u8,
        quality: AudioQuality,
        selection: PlaybackSelection,
    ) -> Result<Option<u64>, String> {
        let mut decks = self.decks.lock().await;
        let Some(prepared) = decks
            .prepared
            .as_ref()
            .filter(|prepared| prepared.id == id)
            .cloned()
        else {
            return Ok(None);
        };
        let Some(incoming_duration) = prepared.duration else {
            return Ok(None);
        };
        let Some((position, duration, Status::Playing)) = decks.active.clock(&prepared.from) else {
            return Ok(None);
        };
        let remaining = duration - position;
        let maximum_overlap = f64::from(seconds).min(incoming_duration / 2.0);
        if decks.paused
            || prepared.quality != quality
            || remaining > maximum_overlap
            || remaining < 0.08
            || seconds == 0
        {
            return Ok(None);
        }
        self.primary
            .admit_selection(Some(selection), || ())
            .map_err(|error| error.to_string())?;
        let overlap = Duration::from_secs_f64(remaining.min(maximum_overlap));
        if overlap < Duration::from_millis(80) {
            return Ok(None);
        }

        let start = async {
            prepared.deck.set_muted(decks.muted).await?;
            let resumed = Instant::now();
            prepared.deck.resume().await?;
            let deadline = Instant::now() + overlap.min(Duration::from_millis(250));
            loop {
                if let Some((_, _, Status::Playing)) = prepared.deck.clock(id) {
                    return Ok::<Instant, String>(resumed);
                }
                if Instant::now() >= deadline {
                    return Err("The next track did not start in time".into());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        .await;
        let resumed = match start {
            Ok(resumed) => resumed,
            Err(error) => {
                decks.cancel_preparation().await;
                return Err(error);
            }
        };
        let Some((position, duration, Status::Playing)) = decks.active.clock(&prepared.from) else {
            decks.cancel_preparation().await;
            return Ok(None);
        };
        let remaining = duration - position;
        if remaining < 0.055 {
            decks.cancel_preparation().await;
            return Ok(None);
        }
        let duration = overlap
            .saturating_sub(resumed.elapsed())
            .min(Duration::from_secs_f64(remaining));
        if duration < STEP {
            decks.cancel_preparation().await;
            return Ok(None);
        }
        let outgoing = std::mem::replace(&mut decks.active, prepared.deck);
        decks.prepared = None;
        decks.fade = Some(Fade {
            id: id.into(),
            from: prepared.from,
            outgoing,
            duration,
            elapsed: Duration::ZERO,
        });
        let this = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move { this.ramp(&id).await });
        Ok(Some(prepared.generation))
    }

    async fn ramp(&self, id: &str) {
        let mut last = Instant::now();
        loop {
            tokio::time::sleep(STEP).await;
            let mut decks = self.decks.lock().await;
            let now = Instant::now();
            let paused = decks.paused;
            let Some(fade) = decks.fade.as_mut().filter(|fade| fade.id == id) else {
                break;
            };
            if !paused {
                fade.elapsed += now - last;
            }
            last = now;
            if fade.elapsed >= fade.duration || fade.outgoing.clock(&fade.from).is_none() {
                decks.finish_fade(true).await;
                break;
            }
            if !paused {
                if let Err(error) = decks.apply_volume().await {
                    eprintln!("[noctane:player] Crossfade ramp stopped: {error}");
                    decks.finish_fade(true).await;
                    break;
                }
            }
        }
    }

    pub async fn pause(&self, paused: bool) -> Result<(), String> {
        let mut decks = self.decks.lock().await;
        let control = |engine: Arc<Engine>| async move {
            if paused {
                engine.pause().await
            } else {
                engine.resume().await
            }
        };
        control(decks.active.clone()).await?;
        if let Some(fade) = &decks.fade {
            if let Err(error) = control(fade.outgoing.clone()).await {
                eprintln!("[noctane:player] Could not pause or resume the outgoing track: {error}");
                decks.finish_fade(true).await;
            }
        }
        decks.paused = paused;
        Ok(())
    }

    pub async fn stop(&self, selection: Option<PlaybackSelection>) -> Result<(), String> {
        let mut decks = self.decks.lock().await;
        self.primary
            .admit_selection(selection, || ())
            .map_err(|error| error.to_string())?;
        decks.cancel_preparation().await;
        decks.finish_fade(false).await;
        decks.active.stop_deck().await
    }

    pub async fn seek(&self, position_ms: u64) -> Result<(), String> {
        let mut decks = self.decks.lock().await;
        decks.cancel_preparation().await;
        decks.finish_fade(true).await;
        decks.active.seek(position_ms).await
    }

    pub async fn set_volume(&self, volume: f64) -> Result<(), String> {
        let mut decks = self.decks.lock().await;
        decks.volume = volume;
        decks.apply_volume().await
    }

    pub async fn set_muted(&self, muted: bool) -> Result<(), String> {
        let mut decks = self.decks.lock().await;
        decks.active.set_muted(muted).await?;
        decks.muted = muted;
        if let Some(fade) = &decks.fade {
            if let Err(error) = fade.outgoing.set_muted(muted).await {
                decks.finish_fade(true).await;
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn apply_settings(
        &self,
        old: &AudioSettings,
        new: &AudioSettings,
    ) -> Result<(), String> {
        let mut decks = self.decks.lock().await;
        if old.options() == new.options() {
            return Ok(());
        }
        decks.cancel_preparation().await;
        decks.finish_fade(true).await;
        decks.active.apply_audio_settings(old, new).await?;
        let spare = decks.secondary.as_ref().map(|secondary| {
            if Arc::ptr_eq(&decks.active, secondary) {
                &self.primary
            } else {
                secondary
            }
        });
        if let Some(spare) = spare {
            if let Err(error) = spare.apply_audio_settings(old, new).await {
                decks.active.apply_audio_settings(new, old).await?;
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn preferences_saved(&self, old: &AudioSettings, new: &AudioSettings) {
        if old.crossfade_seconds != new.crossfade_seconds || old.quality != new.quality {
            let mut decks = self.decks.lock().await;
            decks.cancel_preparation().await;
            if new.crossfade_seconds == 0 || new.crossfade_seconds < old.crossfade_seconds {
                decks.finish_fade(true).await;
            }
        }
    }

    pub async fn shutdown(&self) {
        let mut decks = self.decks.lock().await;
        decks.prepared = None;
        decks.fade = None;
        if let Some(secondary) = &decks.secondary {
            secondary.shutdown_deck().await;
        }
        if let Some(tracker) = &self.secondary_tracker {
            tracker
                .shutdown(super::Player::TRACKER_SHUTDOWN_TIMEOUT)
                .await;
        }
    }
}

impl Decks {
    async fn cancel_preparation(&mut self) {
        if let Some(prepared) = self.prepared.take() {
            if let Err(error) = prepared.deck.stop_deck().await {
                eprintln!("[noctane:player] Could not stop the prepared track: {error}");
            }
        }
    }

    async fn finish_fade(&mut self, restore_volume: bool) {
        if let Some(fade) = self.fade.take() {
            let restore = async {
                if restore_volume {
                    self.active.set_volume(self.volume).await
                } else {
                    Ok(())
                }
            };
            let (stop, restore) = tokio::join!(fade.outgoing.stop_deck(), restore);
            if let Err(error) = stop {
                eprintln!("[noctane:player] Could not stop the outgoing track: {error}");
            }
            if let Err(error) = restore {
                eprintln!("[noctane:player] Could not restore playback volume: {error}");
            }
        }
    }

    async fn apply_volume(&self) -> Result<(), String> {
        if let Some(fade) = &self.fade {
            let fraction = fade.elapsed.as_secs_f64() / fade.duration.as_secs_f64();
            // mpv's software mixer cubes its volume setting. Keep the sum of
            // linear amplitudes constant and preserve the user's master level.
            tokio::try_join!(
                fade.outgoing
                    .set_volume(self.volume * (1.0 - fraction).cbrt()),
                self.active.set_volume(self.volume * fraction.cbrt()),
            )?;
            Ok(())
        } else {
            self.active.set_volume(self.volume).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    struct Fixture {
        root: PathBuf,
        primary: Arc<Engine>,
        crossfade: Arc<Crossfade>,
        client_id: u64,
    }

    impl Fixture {
        async fn new() -> Self {
            assert!(
                super::super::linux::find_executable("mpv".as_ref()).is_some(),
                "Install mpv to run the native crossfade tests"
            );
            let root =
                std::env::temp_dir().join(format!("noctane-crossfade-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let wrapper = root.join("mpv-test");
            fs::write(&wrapper, "#!/bin/sh\nexec mpv --ao=null \"$@\"\n").unwrap();
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
            wav(&root.join("out.wav"), 8, 440.0);
            wav(&root.join("in.wav"), 2, 880.0);
            wav(&root.join("long-in.wav"), 8, 1320.0);
            let primary = Arc::new(Engine::test_local_deck(wrapper));
            let crossfade = Arc::new(Crossfade::new(primary.clone(), None));
            let client_id = crossfade.register_client().await;
            Self {
                root,
                primary,
                crossfade,
                client_id,
            }
        }

        fn order(&self, sequence: u64) -> PlaybackSelection {
            PlaybackSelection {
                client_id: self.client_id,
                sequence,
            }
        }

        fn source(&self, name: &str) -> Source {
            Source {
                target: Target::validate_file(self.root.join(name).to_str().unwrap()).unwrap(),
                headers: Vec::new(),
                cached_blob: None,
                quality: AudioQuality::BestAvailable,
            }
        }

        async fn begin(&self, sequence: u64, id: &str) {
            let (deck, generation) = self
                .crossfade
                .reserve(Some(self.order(sequence)), 0.8)
                .await
                .unwrap();
            deck.play_reserved_with_quality(
                generation,
                self.source("out.wav").target,
                &[],
                0.8,
                id.into(),
                None,
                AudioQuality::BestAvailable,
            )
            .await
            .unwrap();
            wait_for(|| {
                deck.clock(id)
                    .is_some_and(|(_, _, status)| status == Status::Playing)
            })
            .await;
        }

        async fn stage(&self, sequence: u64, id: &str, from: &str) -> Option<PreparedTrack> {
            self.crossfade
                .stage(
                    self.source("in.wav"),
                    id.into(),
                    from.into(),
                    self.order(sequence),
                )
                .await
                .unwrap_or_else(|error| panic!("stage {id}: {error}"))
        }

        async fn finish(self) {
            self.crossfade.shutdown().await;
            self.primary.shutdown().await;
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn wav(path: &Path, seconds: u32, hz: f64) {
        let rate = 8000u32;
        let size = seconds * rate * 2;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((size + 36).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * 2).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(size.to_le_bytes());
        for i in 0..seconds * rate {
            let sample = (4000.0
                * (std::f64::consts::TAU * hz * f64::from(i) / f64::from(rate)).sin())
                as i16;
            bytes.extend(sample.to_le_bytes());
        }
        fs::write(path, bytes).unwrap();
    }

    async fn wait_for(condition: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed out waiting for mpv");
    }

    async fn volume(engine: &Engine) -> f64 {
        engine.test_property("volume").await.as_f64().unwrap()
    }

    #[tokio::test]
    #[ignore = "requires the mpv executable; run with --ignored native_crossfade"]
    async fn native_crossfade_cues_real_audio_mixes_and_retires_the_outgoing_deck() {
        let f = Fixture::new().await;
        for (iteration, seconds) in [1, 4].into_iter().enumerate() {
            let base = iteration as u64 * 8;
            let name = format!("out-{iteration}");
            let next = format!("in-{iteration}");
            f.begin(base + 1, &name).await;
            let outgoing = f.crossfade.decks.lock().await.active.clone();
            let position = if seconds == 1 { 7000 } else { 4200 };
            f.crossfade.seek(position).await.unwrap();
            wait_for(|| {
                outgoing
                    .clock(&name)
                    .is_some_and(|(pos, _, _)| pos >= f64::from(position as u32) / 1000.0 - 0.05)
            })
            .await;
            let incoming_file = if seconds == 1 {
                "in.wav"
            } else {
                "long-in.wav"
            };
            let prepared = f
                .crossfade
                .stage(
                    f.source(incoming_file),
                    next.clone(),
                    name.clone(),
                    f.order(base + 2),
                )
                .await
                .unwrap()
                .unwrap();
            let generation = prepared.generation;
            let incoming = f
                .crossfade
                .decks
                .lock()
                .await
                .prepared
                .as_ref()
                .unwrap()
                .deck
                .clone();
            assert_eq!(incoming.test_property("pause").await, true);
            assert!(incoming.test_property("time-pos").await.as_f64().unwrap() < 0.06);
            assert_eq!(volume(&incoming).await, 0.0);
            assert_eq!(
                f.crossfade
                    .start(&next, 0, AudioQuality::BestAvailable, f.order(base + 3))
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                f.crossfade
                    .start(&next, seconds, AudioQuality::DataSaver, f.order(base + 4))
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                f.crossfade
                    .start(
                        &next,
                        seconds,
                        AudioQuality::BestAvailable,
                        f.order(base + 5)
                    )
                    .await
                    .unwrap(),
                Some(generation)
            );
            let duration = f
                .crossfade
                .decks
                .lock()
                .await
                .fade
                .as_ref()
                .unwrap()
                .duration;
            assert!(duration <= Duration::from_secs(u64::from(seconds)));
            assert!(duration > Duration::from_millis(if seconds == 1 { 350 } else { 2300 }));
            tokio::time::sleep(Duration::from_millis(120)).await;
            assert_eq!(outgoing.clock(&name).unwrap().2, Status::Playing);
            assert_eq!(incoming.clock(&next).unwrap().2, Status::Playing);
            f.crossfade.set_volume(0.6).await.unwrap();
            f.crossfade.pause(true).await.unwrap();
            let (left, right) = tokio::join!(volume(&outgoing), volume(&incoming));
            assert!(
                left > 0.0
                    && right > 0.0
                    && ((left / 60.0).powi(3) + (right / 60.0).powi(3) - 1.0).abs() < 0.08,
                "observed mpv volumes {left}, {right}"
            );
            assert_eq!(outgoing.test_property("pause").await, true);
            assert_eq!(incoming.test_property("pause").await, true);
            f.crossfade.set_muted(true).await.unwrap();
            assert_eq!(outgoing.test_property("mute").await, true);
            assert_eq!(incoming.test_property("mute").await, true);
            f.crossfade.set_muted(false).await.unwrap();
            f.crossfade.pause(false).await.unwrap();
            tokio::time::sleep(duration + Duration::from_millis(150)).await;
            assert!(outgoing.clock(&name).is_none());
            assert_eq!(volume(&incoming).await, 60.0);
            f.crossfade.stop(Some(f.order(base + 6))).await.unwrap();
            assert!(incoming.clock(&next).is_none());
        }
        f.finish().await;
    }

    #[tokio::test]
    #[ignore = "requires the mpv executable; run with --ignored native_crossfade"]
    async fn native_crossfade_cancellation_seek_stop_and_rapid_replacement() {
        let f = Fixture::new().await;
        f.begin(1, "original").await;
        assert!(f.crossfade.decks.lock().await.secondary.is_none());
        assert!(f.stage(2, "removed", "original").await.is_some());
        assert!(f.crossfade.cancel("removed", f.order(3)).await);
        assert!(f.stage(2, "out-of-order", "original").await.is_none());
        assert!(f.stage(4, "before-seek", "original").await.is_some());
        f.crossfade.seek(5900).await.unwrap();
        assert_eq!(
            f.crossfade
                .start("before-seek", 3, AudioQuality::BestAvailable, f.order(5))
                .await
                .unwrap(),
            None
        );

        let prepared = f.stage(6, "transition", "original").await.unwrap();
        assert_eq!(prepared.duration_ms, 2000);
        assert!(f
            .crossfade
            .start("transition", 3, AudioQuality::BestAvailable, f.order(7))
            .await
            .unwrap()
            .is_none());
        wait_for(|| {
            f.primary
                .clock("original")
                .is_some_and(|(position, _, _)| position >= 7.0)
        })
        .await;
        assert!(f
            .crossfade
            .start("transition", 3, AudioQuality::BestAvailable, f.order(8))
            .await
            .unwrap()
            .is_some());
        assert!(f.crossfade.cancel("transition", f.order(9)).await);
        assert_eq!(volume(&f.primary).await, 80.0);
        f.crossfade.seek(7100).await.unwrap();
        wait_for(|| {
            f.primary
                .clock("original")
                .is_some_and(|(position, _, _)| position >= 7.0)
        })
        .await;

        assert!(f.stage(10, "tail", "original").await.is_some());
        assert!(f
            .crossfade
            .start("tail", 3, AudioQuality::BestAvailable, f.order(11))
            .await
            .unwrap()
            .is_some());
        f.crossfade.stop(Some(f.order(12))).await.unwrap();
        assert!(f.crossfade.decks.lock().await.fade.is_none());
        assert!(f.primary.clock("original").is_none());
        f.begin(13, "first-skip").await;
        f.begin(14, "last-skip").await;
        assert!(f.crossfade.reserve(Some(f.order(13)), 0.9).await.is_err());
        assert!(f.stage(15, "stale", "first-skip").await.is_none());
        f.finish().await;
    }
}
