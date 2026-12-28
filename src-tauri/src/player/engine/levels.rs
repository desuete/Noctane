use std::collections::VecDeque;

use serde_json::{json, Value};

// Use native filter names so mpv rejects a missing filter at "af add", before loading media.
pub(super) fn add_meter() -> Vec<Value> {
    vec![
        json!("af"),
        json!("add"),
        json!(concat!(
            "@noctane:astats=metadata=1:reset=1:measure_perchannel=none:measure_overall=RMS_level,",
            "@noctane-pts:ametadata=mode=print:key=lavfi.astats.Overall.RMS_level"
        )),
    ]
}

// The decoder can run seconds ahead of the output device. Keep only timestamped RMS values.
#[derive(Default)]
pub(super) struct Levels {
    frame_pts: Option<f64>,
    queued: VecDeque<(f64, f32)>,
    last_sent: Option<f64>,
}

impl Levels {
    pub(super) fn metadata(&mut self, line: &str) {
        let line = line.trim();
        if let Some((_, pts)) = line.split_once("pts_time:") {
            self.frame_pts = pts.parse::<f64>().ok().filter(|pts| pts.is_finite());
        } else if let Some((_, value)) = line.split_once("lavfi.astats.Overall.RMS_level=") {
            let (Some(pts), Ok(db)) = (self.frame_pts.take(), value.parse::<f32>()) else {
                return;
            };
            // Digital silence is -inf. Never send non-finite numbers over JSON.
            if db.is_finite() || db == f32::NEG_INFINITY {
                if self.queued.len() == 512 {
                    self.queued.pop_front();
                }
                self.queued.push_back((pts, db.clamp(-96.0, 0.0)));
            }
        }
    }

    pub(super) fn at(&mut self, audio_pts: f64) -> Option<f32> {
        if self.last_sent.is_some_and(|last| audio_pts - last < 0.05) {
            return None;
        }
        // Keep short transients between clock ticks, but discard old frames after a jump.
        let mut loudest: Option<f32> = None;
        while let Some(&(pts, db)) = self.queued.front() {
            if pts > audio_pts {
                break;
            }
            self.queued.pop_front();
            if audio_pts - pts <= 0.25 {
                loudest = Some(loudest.map_or(db, |old| old.max(db)));
            }
        }
        if loudest.is_some() {
            self.last_sent = Some(audio_pts);
        }
        loudest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_output_time_and_distinguishes_silence_from_missing_data() {
        let mut levels = Levels::default();
        for (pts, db) in [
            (0.0, "-inf"),
            (0.03, "-42"),
            (0.2, "-6"),
            (0.22, "-30"),
            (0.3, "NaN"),
        ] {
            levels.metadata(&format!("filter: frame:0 pts:0 pts_time:{pts}\n"));
            levels.metadata(&format!("filter: lavfi.astats.Overall.RMS_level={db}\n"));
        }
        assert_eq!(levels.at(0.01), Some(-96.0));
        assert_eq!(levels.at(0.04), None);
        assert_eq!(levels.at(0.1), Some(-42.0));
        assert_eq!(levels.at(0.19), None);
        assert_eq!(levels.at(0.23), Some(-6.0));
        assert_eq!(levels.at(0.35), None);
    }
}
