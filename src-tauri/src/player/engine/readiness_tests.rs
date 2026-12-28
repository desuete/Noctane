use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

// Real mpv, local HTTP, a deterministic extractor executable, and silent audio output.
struct Fixture {
    engine: Engine,
    root: PathBuf,
    address: std::net::SocketAddr,
    requests: Arc<StdMutex<Vec<(String, u16)>>>,
    deadlines: Arc<StdMutex<HashMap<String, SystemTime>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let mpv = super::super::linux::find_executable("mpv".as_ref())
            .expect("install mpv for this integration test");
        let root = std::env::temp_dir().join(format!("noctane-ready-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let deadlines = Arc::new(StdMutex::new(HashMap::new()));
        let server = tokio::spawn(serve(listener, requests.clone(), deadlines.clone()));

        fn executable(path: &Path, text: &str) {
            fs::write(path, text).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut engine = tests::test_engine();
        engine.path = root.join("mpv");
        executable(
            &engine.path,
            &format!(
                "#!/bin/sh\necho $$ > '{}/pid'\nexec '{}' --ao=null \"$@\"\n",
                root.display(),
                mpv.display(),
            ),
        );
        let extractor = root.join("yt-dlp");
        executable(
            &extractor,
            r#"#!/bin/sh
set -eu
cd -- "${0%/*}"
checked=0
for arg do
    case "$arg" in
        --no-warnings) exit 2 ;;
        --check-formats) checked=1 ;;
        '%(.{url,http_headers,available_at})j') projection=1 ;;
        'youtube:player_client=visionos;skip=hls,dash') clients=visionos_direct ;;
        'youtube:player_client=visionos,tv_samsung') clients=combined ;;
        https://www.youtube.com/watch\?v=*) vid=${arg##*=} ;;
    esac
done
test "${projection:-0}" = "1"
test "${clients:-}" = "combined" || test "$clients" = "visionos_direct"
echo "$vid $checked" >> calls
echo "$vid $clients" >> clients
case "$vid" in
    throttled) if [ ! -f "$vid.json" ]; then
        echo 'WARNING: [youtube] Unable to download webpage: HTTP Error 429: Too Many Requests' >&2
        echo "ERROR: [youtube] Sign in to confirm you're not a bot" >&2
        exit 1
    fi ;;
    challenge) echo "ERROR: Sign in to confirm you're not a bot" >&2; exit 1 ;;
    private) echo 'ERROR: Private video. Sign in to view it' >&2; exit 1 ;;
    noaudio) echo 'ERROR: Requested format is not available' >&2; exit 1 ;;
    fallback) if [ "$clients" = "visionos_direct" ]; then
        echo 'ERROR: Requested format is not available' >&2
        exit 1
    fi ;;
    timeout) exec sleep 5 ;;
    joined) sleep 0.15 ;;
    dns) if [ "$(grep -c '^dns ' calls)" = 1 ]; then
        echo 'Temporary failure in name resolution' >&2
        exit 1
    fi ;;
esac
if [ "$checked" = 1 ] && [ -f "$vid.checked" ]; then
    cat "$vid.checked"
else
    cat "$vid.json"
fi
"#,
        );
        engine.yt_dlp = Some(extractor);
        Self {
            engine,
            root,
            address,
            requests,
            deadlines,
            server,
        }
    }

    fn metadata(&self, vid: &str, path: &str, delay: Duration) -> Value {
        let deadline = SystemTime::now() + delay;
        self.deadlines.lock().unwrap().insert(path.into(), deadline);
        let info = json!({
            "url": format!("http://{}{}", self.address, path),
            "available_at": deadline.duration_since(UNIX_EPOCH).unwrap().as_secs_f64(),
        });
        fs::write(self.root.join(format!("{vid}.json")), info.to_string()).unwrap();
        info
    }

    async fn play(&self, vid: &str) -> Result<u64, String> {
        self.engine
            .play(
                Target::Url(format!("https://www.youtube.com/watch?v={vid}")),
                &[],
                0.2,
                vid.into(),
                None,
            )
            .await
    }

    fn hits(&self, path: &str) -> Vec<u16> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(name, code)| (name == path).then_some(*code))
            .collect()
    }

    fn calls(&self, vid: &str) -> Vec<u8> {
        fs::read_to_string(self.root.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(name, mode)| (name == vid).then(|| mode.parse().unwrap()))
            .collect()
    }

    async fn wait_until_cached(&self, vid: &str) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while self.engine.yt_dlp_cache.get(vid).is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn wait_until_active(&self, previous_generation: u64) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while self.engine.shared.active_playback_id().generation <= previous_generation {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = fs::remove_dir_all(&self.root);
    }
}

type Requests = Arc<StdMutex<Vec<(String, u16)>>>;
type Deadlines = Arc<StdMutex<HashMap<String, SystemTime>>>;

// One second of 8 kHz mono PCM per amplitude.
fn wav(amplitudes: &[i16]) -> Vec<u8> {
    let size = amplitudes.len() as u32 * 16000;
    let mut wav = b"RIFF".to_vec();
    wav.extend((size + 36).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(8000_u32.to_le_bytes());
    wav.extend(16000_u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(size.to_le_bytes());
    for &amp in amplitudes {
        for i in 0..8000 {
            wav.extend(if i % 20 < 10 { amp } else { -amp }.to_le_bytes());
        }
    }
    wav
}

async fn serve(listener: TcpListener, requests: Requests, deadlines: Deadlines) {
    let wav = Arc::new(wav(&[800]));
    while let Ok((mut socket, _)) = listener.accept().await {
        let (wav, requests, deadlines) = (wav.clone(), requests.clone(), deadlines.clone());
        tokio::spawn(async move {
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or_default() == 0 {
                return;
            }
            let Some(path) = line.split_whitespace().nth(1).map(str::to_owned) else {
                return;
            };
            loop {
                line.clear();
                if reader.read_line(&mut line).await.unwrap_or_default() == 0 || line == "\r\n" {
                    break;
                }
            }
            let code = match path.as_str() {
                "/forbidden" => 403,
                "/missing" => 404,
                "/gone" => 410,
                "/limited" => 429,
                "/stall" => 0,
                _ if deadlines
                    .lock()
                    .unwrap()
                    .get(&path)
                    .is_some_and(|at| *at > SystemTime::now()) =>
                {
                    403
                }
                _ => 200,
            };
            requests.lock().unwrap().push((path.clone(), code));
            if code == 0 {
                // Outlast the test startup deadline without relying on DNS or external HTTP.
                tokio::time::sleep(Duration::from_secs(3)).await;
                return;
            }
            let body = match (code, path.as_str()) {
                (200, "/broken") => b"not an audio stream".as_slice(),
                (200, _) => wav.as_slice(),
                _ => &[],
            };
            let header = format!("HTTP/1.1 {code} Test\r\nConnection: close\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n", body.len());
            if socket.write_all(header.as_bytes()).await.is_ok() {
                let _ = socket.write_all(body).await;
            }
        });
    }
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn audio_levels_follow_real_pcm_across_pause_seek_and_replacement() {
    let mut f = Fixture::new().await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    f.engine.app = AppEmitter::Capture(tx);
    let file = f.root.join("levels.wav");
    fs::write(&file, wav(&[256, 16384, 0, 0])).unwrap();
    let first = f
        .engine
        .play(Target::File(file), &[], 0.2, "levels".into(), None)
        .await
        .unwrap();

    async fn level(rx: &mut mpsc::UnboundedReceiver<PlayerEvent>, id: u64) -> f32 {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let PlayerEvent::AudioLevel { generation, db } = rx.recv().await.unwrap() {
                    if generation == id {
                        return db;
                    }
                }
            }
        })
        .await
        .expect("no audio level from mpv")
    }

    assert!((level(&mut rx, first).await + 42.14).abs() < 0.1);
    f.engine.pause().await.unwrap();
    while rx.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(250)).await;
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, PlayerEvent::AudioLevel { .. }));
    }
    f.engine.seek(1250).await.unwrap();
    f.engine.resume().await.unwrap();
    assert!((level(&mut rx, first).await + 6.02).abs() < 0.1);
    f.engine.seek(2500).await.unwrap();
    assert_eq!(level(&mut rx, first).await, -96.0);
    f.metadata("quiet", "/quiet", Duration::ZERO);
    let next = f.play("quiet").await.unwrap();
    assert!((level(&mut rx, next).await + 32.25).abs() < 0.1);
    f.engine.stop(None).await.unwrap();
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn invalid_media_never_confirms_start_and_a_rejected_cached_url_is_renewed_once() {
    let f = Fixture::new().await;
    assert!(f.engine.check_ipc().await);
    let file = f.root.join("invalid.wav");
    fs::write(&file, b"not a wave").unwrap();
    let failed = f
        .engine
        .play(Target::File(file), &[], 0.2, "bad-file".into(), None)
        .await;
    assert!(failed.is_err());
    assert!(f.engine.clock("bad-file").is_none());
    f.metadata("broken", "/broken", Duration::ZERO);
    let fresh = f.metadata("unused", "/fresh", Duration::ZERO);
    fs::write(f.root.join("broken.checked"), fresh.to_string()).unwrap();
    f.engine
        .prefetch_yt_dlp("broken", None, None)
        .await
        .unwrap();
    f.wait_until_cached("broken").await;
    f.play("broken").await.unwrap();
    f.play("broken").await.unwrap();
    assert_eq!(f.calls("broken"), [0, 1]);
    assert_eq!(f.hits("/broken"), [200]);
    assert_eq!(f.hits("/fresh"), [200, 200]);
    f.metadata("forbidden", "/forbidden", Duration::ZERO);
    assert!(f.play("forbidden").await.unwrap_err().contains("403"));
    assert_eq!(f.calls("forbidden"), [0, 1]);
    assert!(f.engine.yt_dlp_cache.get("forbidden").is_none());
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn local_http_ready_stream_is_shared_prefetched_and_reused() {
    let f = Fixture::new().await;
    assert!(f.engine.check_ipc().await);
    f.metadata("joined", "/ready", Duration::from_millis(850));
    assert_eq!(
        f.engine
            .prefetch_yt_dlp("joined", None, None)
            .await
            .unwrap(),
        PrefetchDisposition::Started
    );
    let resolve = f.engine.yt_dlp_cache.resolve_for_play(
        "joined",
        f.engine.yt_dlp.clone().unwrap(),
        ExtractionMode::Unchecked,
    );
    let (generation, shared, ()) = tokio::join!(f.play("joined"), resolve, async {
        f.wait_until_cached("joined").await;
        assert!(f.hits("/ready").is_empty());
        assert_eq!(f.engine.yt_dlp_cache.prefetch_sem.available_permits(), 2);
    });
    let generation = generation.unwrap();
    let shared = shared.unwrap();
    assert!(Arc::ptr_eq(
        &shared,
        &f.engine.yt_dlp_cache.get("joined").unwrap()
    ));
    assert_eq!(f.hits("/ready"), [200]);
    assert_eq!(f.calls("joined"), [0]);
    assert!(shared.ready_at.unwrap() <= Instant::now());

    f.engine.stop(None).await.unwrap();
    assert!(f.play("joined").await.unwrap() > generation);
    assert_eq!(f.hits("/ready"), [200, 200]);
    assert_eq!(f.calls("joined"), [0]);

    f.metadata("prepared", "/prepared", Duration::ZERO);
    assert_eq!(
        f.engine
            .prefetch_yt_dlp("prepared", None, None)
            .await
            .unwrap(),
        PrefetchDisposition::Started,
    );
    f.wait_until_cached("prepared").await;
    assert!(f
        .engine
        .yt_dlp_cache
        .get("prepared")
        .unwrap()
        .ready_at
        .is_none());
    assert!(f.play("prepared").await.is_ok());
    assert_eq!(f.hits("/prepared"), [200]);
    assert_eq!(f.calls("prepared"), [0]);
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn local_http_replacement_stop_crash_and_expiry_cancel_early_loads() {
    let f = Fixture::new().await;
    assert!(f.engine.check_ipc().await);
    f.metadata("old", "/old", Duration::from_secs(5));
    f.metadata("next", "/next", Duration::ZERO);

    let (old, next) = tokio::join!(f.play("old"), async {
        f.wait_until_cached("old").await;
        assert!(f.hits("/old").is_empty());
        f.play("next").await
    });
    assert!(old.unwrap_err().contains("replaced"));
    let next = next.unwrap();

    let (stopped, ()) = tokio::join!(f.play("old"), async {
        f.wait_until_active(next).await;
        f.engine.stop(None).await.unwrap();
    });
    assert!(stopped.unwrap_err().contains("replaced"));

    let previous = f.engine.shared.generation.load(Ordering::SeqCst);
    let (crashed, ()) = tokio::join!(f.play("old"), async {
        f.wait_until_active(previous).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        let pid = fs::read_to_string(f.root.join("pid"))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    });
    assert!(crashed.unwrap_err().contains("Communication"));
    assert!(
        f.play("next").await.is_ok(),
        "a replacement mpv session should play"
    );
    assert!(f.hits("/old").is_empty());
    assert_eq!(f.calls("old"), [0]);

    let info = f.metadata("expiring", "/expiring", Duration::from_millis(300));
    let stream = ResolvedStream::new(
        serde_json::from_value(info).unwrap(),
        Duration::from_millis(100),
    )
    .unwrap();
    f.engine
        .yt_dlp_cache
        .cache
        .lock()
        .unwrap()
        .insert("expiring".into(), Arc::new(stream));
    let replacement = f.metadata("expiring", "/renewed", Duration::ZERO);
    fs::write(f.root.join("expiring.checked"), replacement.to_string()).unwrap();
    assert!(f.play("expiring").await.is_ok());
    assert!(f.hits("/expiring").is_empty());
    assert_eq!(f.hits("/renewed"), [200]);
    assert_eq!(f.calls("expiring"), [1]);
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn rapid_skips_play_only_the_final_track_while_older_extractions_are_pending() {
    let f = Arc::new(Fixture::new().await);
    assert!(f.engine.check_ipc().await);
    let cache = &f.engine.yt_dlp_cache;
    let (started, mut extractions) = mpsc::unbounded_channel();
    let server = f.address;
    cache.set_test_extract(Some(Arc::new(move |id, _| {
        let (release, proceed) = oneshot::channel();
        started.send((id.clone(), release)).unwrap();
        proceed
            .blocking_recv()
            .map_err(|_| "test ended".to_string())?;
        Ok(format!("http://{server}/{id}"))
    })));
    async fn next_extraction(
        extractions: &mut mpsc::UnboundedReceiver<(String, oneshot::Sender<()>)>,
        expected: &str,
    ) -> oneshot::Sender<()> {
        let (id, release) = tokio::time::timeout(Duration::from_secs(2), extractions.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(id, expected);
        release
    }
    let play = |id| {
        let fixture = f.clone();
        tokio::spawn(async move { fixture.play(id).await })
    };
    let replaced = |play: tokio::task::JoinHandle<Result<u64, String>>| async {
        let error = tokio::time::timeout(Duration::from_secs(2), play)
            .await
            .expect("replacement must resolve before the extractor is released")
            .unwrap()
            .unwrap_err();
        assert!(error.contains("replaced"), "{error}");
    };

    assert_eq!(
        f.engine.prefetch_yt_dlp("first", None, None).await.unwrap(),
        PrefetchDisposition::Started
    );
    let release_first = next_extraction(&mut extractions, "first").await;
    let first = play("first");
    tokio::time::timeout(Duration::from_secs(2), async {
        while cache.in_flight.lock().unwrap()["first"]
            .result
            .receiver_count()
            != 1
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let second = play("second");
    let release_second = next_extraction(&mut extractions, "second").await;
    replaced(first).await;

    let info = f.metadata("unready", "/unready", Duration::from_secs(20));
    let unready_stream =
        ResolvedStream::new(serde_json::from_value(info).unwrap(), cache.ttl).unwrap();
    cache
        .cache
        .lock()
        .unwrap()
        .insert("unready".into(), Arc::new(unready_stream));
    let previous = f.engine.shared.active_playback_id().generation;
    let unready = play("unready");
    f.wait_until_active(previous).await;
    replaced(second).await;

    // An older command whose target resolution finishes late must also be rejected.
    let delayed = f.engine.reserve_playback();
    let last = play("last");
    let release_last = next_extraction(&mut extractions, "last").await;
    replaced(unready).await;
    assert!(!cache.in_flight.lock().unwrap().contains_key("second"));
    release_last.send(()).unwrap();
    let generation = tokio::time::timeout(Duration::from_secs(2), last)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let delayed_error = f
        .engine
        .play_reserved(
            delayed,
            Target::Url("https://www.youtube.com/watch?v=delayed".into()),
            &[],
            0.2,
            "delayed".into(),
            None,
        )
        .await
        .unwrap_err();
    assert!(delayed_error.contains("replaced"));

    // The genuine background extraction can finish and populate the cache after MPV starts.
    release_first.send(()).unwrap();
    release_second.send(()).unwrap();
    f.wait_until_cached("first").await;
    assert_eq!(f.engine.shared.active_playback_id().generation, generation);
    assert_eq!(f.hits("/last"), [200]);
    for path in ["/first", "/second", "/unready", "/delayed"] {
        assert!(f.hits(path).is_empty(), "{path} reached MPV");
    }
    assert!(cache.get("second").is_none());
    assert_eq!(cache.playback_sem.available_permits(), 1);
    assert!(extractions.try_recv().is_err());
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn late_delivery_of_an_older_selection_cannot_replace_the_latest_mpv_load() {
    let f = Fixture::new().await;
    assert!(f.engine.check_ipc().await);
    let client_id = f.engine.register_playback_client();
    let selection = |sequence| {
        Some(PlaybackSelection {
            client_id,
            sequence,
        })
    };
    let (begin, mut began) = mpsc::unbounded_channel();
    let (release, proceed) = oneshot::channel();
    let proceed = StdMutex::new(Some(proceed));
    let address = f.address;
    f.engine
        .yt_dlp_cache
        .set_test_extract(Some(Arc::new(move |id, _| {
            begin.send(id).unwrap();
            proceed
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .blocking_recv()
                .unwrap();
            Ok(format!("http://{address}/latest"))
        })));

    let latest = f.engine.reserve_selection(selection(2)).unwrap();
    let (result, ()) = tokio::join!(
        f.engine.play_reserved(
            latest,
            Target::Url("https://www.youtube.com/watch?v=latest".into()),
            &[],
            0.2,
            "latest".into(),
            None,
        ),
        async {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), began.recv())
                    .await
                    .unwrap(),
                Some("latest".into())
            );
            assert_eq!(
                f.engine.reserve_selection(selection(1)),
                Err(Failure::Replaced)
            );
            release.send(()).unwrap();
        },
    );
    assert_eq!(result.unwrap(), latest);
    assert_eq!(f.engine.shared.active_playback_id().generation, latest);
    assert_eq!(f.hits("/latest"), [200]);
    assert!(began.try_recv().is_err());
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn local_http_recovery_and_timeouts_remain_bounded() {
    let f = Fixture::new().await;
    for (vid, status, initial_hits) in
        [("forbidden", 403, 1), ("missing", 404, 1), ("gone", 410, 1)]
    {
        let initial_path = format!("/{vid}");
        let fresh_path = format!("/{vid}-fresh");
        f.metadata(vid, &initial_path, Duration::ZERO);
        let replacement = f.metadata("unused", &fresh_path, Duration::ZERO);
        fs::write(
            f.root.join(format!("{vid}.checked")),
            replacement.to_string(),
        )
        .unwrap();
        assert!(f.play(vid).await.is_ok());
        assert_eq!(f.hits(&initial_path), vec![status; initial_hits]);
        assert_eq!(f.hits(&fresh_path), [200]);
        assert_eq!(f.calls(vid), [0, 1]);
        assert!(f
            .engine
            .yt_dlp_cache
            .get(vid)
            .unwrap()
            .url
            .ends_with(&fresh_path));
    }

    f.metadata("limited", "/limited", Duration::ZERO);
    assert!(f.play("limited").await.unwrap_err().contains("429"));
    assert_eq!(f.hits("/limited"), [429]);
    assert_eq!(f.calls("limited"), [0]);

    f.metadata("dns", "/dns", Duration::ZERO);
    assert!(f.play("dns").await.is_ok());
    assert_eq!(f.calls("dns"), [0, 0]);
    assert_eq!(f.hits("/dns"), [200]);

    assert!(f.play("timeout").await.unwrap_err().contains("too long"));
    assert_eq!(f.calls("timeout"), [0, 0]);
    assert!(f.engine.yt_dlp_cache.get("timeout").is_none());

    f.metadata("stall", "/stall", Duration::ZERO);
    assert!(f.play("stall").await.unwrap_err().contains("too long"));
    assert_eq!(f.calls("stall"), [0]);
    assert!((1..=2).contains(&f.hits("/stall").len()));
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn local_http_throttling_stops_speculative_retries_without_poisoning_playback() {
    let f = Fixture::new().await;
    let prefetch = |vid| f.engine.prefetch_yt_dlp(vid, None, None);
    assert!(f.play("throttled").await.unwrap_err().contains("HTTP 429"));
    assert!(f.engine.yt_dlp_cache.get("throttled").is_none());
    assert_eq!(
        prefetch("throttled").await.unwrap(),
        PrefetchDisposition::Unavailable
    );
    assert_eq!(f.calls("throttled"), [0]);

    f.metadata("working", "/working", Duration::ZERO);
    assert_eq!(
        prefetch("working").await.unwrap(),
        PrefetchDisposition::Started
    );
    f.wait_until_cached("working").await;
    f.play("working").await.unwrap();
    assert_eq!(f.calls("working"), [0]);
    assert_eq!(f.hits("/working"), [200]);

    f.metadata("throttled", "/restored", Duration::ZERO);
    f.play("throttled").await.unwrap();
    assert_eq!(f.calls("throttled"), [0, 0]);
    assert_eq!(f.hits("/restored"), [200]);
    assert_eq!(
        prefetch("throttled").await.unwrap(),
        PrefetchDisposition::Cached
    );
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn local_http_terminal_extractor_errors_and_exhausted_format_fallback_are_distinct() {
    let f = Fixture::new().await;
    for (vid, reason, calls) in [
        ("challenge", "human verification", 1),
        ("private", "account", 1),
        ("noaudio", "No supported audio format", 2),
    ] {
        assert!(f.play(vid).await.unwrap_err().contains(reason));
        assert_eq!(f.calls(vid), vec![0; calls]);
        assert!(f.engine.yt_dlp_cache.get(vid).is_none());
    }
    assert!(f.requests.lock().unwrap().is_empty());
    f.engine.shutdown().await;
}

#[tokio::test]
#[ignore = "requires installed Linux mpv"]
async fn local_http_falls_back_to_manifest_capable_profile_when_direct_audio_is_missing() {
    let f = Fixture::new().await;
    f.metadata("fallback", "/fallback", Duration::ZERO);
    assert!(f.play("fallback").await.is_ok());
    assert_eq!(f.hits("/fallback"), [200]);
    assert_eq!(
        fs::read_to_string(f.root.join("clients")).unwrap(),
        "fallback visionos_direct\nfallback combined\n"
    );
    assert_eq!(f.calls("fallback"), [0, 0]);
    f.engine.shutdown().await;
}
