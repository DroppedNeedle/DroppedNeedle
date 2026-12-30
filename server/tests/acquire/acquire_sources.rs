//! Every download source through the one source trait: slskd and SABnzbd
//! against their loopback mocks, a Usenet job followed on the client that
//! took it, and the example plugin client as a real
//! subprocess (needs `python3` on PATH). Each is driven the way the worker
//! drives it: enqueue, poll to the end, the landed files inside the
//! client's own folder, discard, abort. Every Usenet indexer through the
//! one indexer trait: Newznab and Prowlarr against their mocks answering,
//! refusing the key and limiting with `Retry-After`, and a plugin indexer
//! as a real subprocess. Plus the gates that keep a source's stored text
//! in the one conversion and the Usenet backend in the wiring.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use crate::common::acquire::no_targets;
use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::sources::SourceError;
use droppedneedle_acquire::downloads::store::NewTask;
use droppedneedle_acquire::downloads::{DownloadSource, LeftoverCheck, SourceHandle, SourceTag};
use droppedneedle_acquire::plugin_source::{PluginDownloadSource, ReleasePolicy};
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::slskd::{
    DownloadPolicy, ReqwestSlskdHttp, SlskdClient, SlskdRepository,
};
use droppedneedle_acquire::sources::{SlskdSource, UsenetSource};
use droppedneedle_acquire::target::SearchTarget;
use droppedneedle_acquire::usenet::indexer::{Indexer, IndexerQuery, PluginIndexers};
use droppedneedle_acquire::usenet::newznab::{
    NewznabClient, NewznabIndexer, NewznabIndexerEntry, usenet_identity,
};
use droppedneedle_acquire::usenet::nzbget::{NzbgetClient, NzbgetQueue};
use droppedneedle_acquire::usenet::policy::UsenetPolicy;
use droppedneedle_acquire::usenet::prowlarr::{ProwlarrClient, ProwlarrIndexer};
use droppedneedle_acquire::usenet::queue::{UsenetClients, UsenetQueue};
use droppedneedle_acquire::usenet::sabnzbd::{SabnzbdClient, SabnzbdQueue};
use droppedneedle_kernel::runtime_config::ConfigStore;
use droppedneedle_kernel::runtime_config::crypto::Crypto;
use droppedneedle_kernel::runtime_config::sections::PluginConfig;
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_plugins::process::ProcessLauncher;
use droppedneedle_plugins::runtime::RuntimeState;
use droppedneedle_providers::newznab::NewznabIndexers;
use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};
use droppedneedle_testkit::nzbget::NzbgetMock;
use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
use droppedneedle_testkit::usenet::{
    NewznabMock, NewznabScenario, ProwlarrMock, ProwlarrScenario, SabnzbdMock, serve_loopback,
};
use serde_json::json;

use crate::common::ScratchDir;
use crate::common::bundles::quiet_ticks;

const WAIT: Duration = Duration::from_secs(5);

/// A journal on a scratch database holding one album task.
async fn journal_with_task(task_id: &str, artist: &str, album: &str) -> Arc<Journal> {
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let task = NewTask {
        id: task_id.to_owned(),
        user_id: "u1".to_owned(),
        artist_name: artist.to_owned(),
        album_title: album.to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        origin: "user".to_owned(),
        retry_count: 0,
    };
    journal
        .run("test.seed", move |store| {
            store.insert_task(&task, 1_700_000_000.0)
        })
        .await
        .expect("task inserts");
    journal
}

/// Drive one source the way the worker does and check what every source
/// owes it. `finish` stands in for the client finishing the job.
async fn conforms(
    source: Arc<dyn DownloadSource>,
    tag: SourceTag,
    task_id: &str,
    finish: impl FnOnce(&SourceHandle),
) {
    assert_eq!(source.tag(), tag);
    let handle = source.enqueue(task_id, 0).await.expect("enqueues");
    assert_eq!(handle.source, tag, "the handle names its source");
    finish(&handle);

    let progress = source.poll(&handle).await.expect("polls");
    assert!(
        progress.all_terminal && progress.all_succeeded,
        "{tag}: the job ends: {progress:?}"
    );

    let landed = source.landed(&handle).await.expect("reports what landed");
    assert!(!landed.files.is_empty(), "{tag}: something landed");
    for file in &landed.files {
        assert!(
            landed
                .mounts
                .iter()
                .any(|mount| file.path.starts_with(mount.path())),
            "{tag}: {} lies inside the client's folders {:?}",
            file.path.display(),
            landed.mounts
        );
    }

    source.discard(&handle).await.expect("discards");
    source.abort(&handle).await.expect("aborts");
}

#[tokio::test]
async fn slskd_conforms() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let folder = "@@music\\Portishead\\Dummy (1994)";
    mock.script_responses(vec![json!({
        "username": "peer", "hasFreeUploadSlot": true, "uploadSpeed": 1_000_000,
        "queueLength": 0, "fileCount": 2, "lockedFileCount": 0, "lockedFiles": [], "token": 1,
        "files": [
            {"filename": format!("{folder}\\01 Mysterons.flac"), "size": 4,
             "extension": "flac", "bitDepth": 16, "sampleRate": 44100, "length": 300},
            {"filename": format!("{folder}\\02 Sour Times.flac"), "size": 4,
             "extension": "flac", "bitDepth": 16, "sampleRate": 44100, "length": 250},
        ],
    })]);
    let dir = ScratchDir::new("source-slskd");
    let mount = dir.join("downloads");
    let landed = mount.join("Dummy (1994)");
    std::fs::create_dir_all(&landed).expect("mount");
    for name in ["01 Mysterons.flac", "02 Sour Times.flac"] {
        std::fs::write(landed.join(name), b"fLaC").expect("file lands");
    }
    let repo = SlskdRepository::new(
        SlskdClient::new(ReqwestSlskdHttp::new(
            reqwest::Client::new(),
            &mock.base_url(),
            MOCK_API_KEY,
        )),
        &mock.base_url(),
        MOCK_API_KEY,
        mount,
        DownloadPolicy {
            search_timeout: Duration::from_secs(2),
            completion_grace: Duration::from_secs(2),
            poll_interval: Duration::from_millis(10),
            ..DownloadPolicy::default()
        },
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let journal = journal_with_task("t-slskd", "Portishead", "Dummy").await;
    let source = Arc::new(SlskdSource::new(
        Arc::new(repo),
        journal.clone(),
        no_targets(&journal).await,
    ));
    conforms(source, SourceTag::Soulseek, "t-slskd", |_| {}).await;
}

/// A Newznab feed with one release whose NZB the SABnzbd mock serves.
fn feed(nzb_url: &str) -> Router {
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>
  <newznab:response offset="0" total="1"/>
  <item>
   <title>Portishead - Dummy (1994) [FLAC]</title>
   <guid>dummy-flac</guid>
   <enclosure url="{nzb_url}" length="314572800" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="314572800"/>
   <newznab:attr name="files" value="12"/>
  </item>
 </channel>
</rss>"#
    );
    Router::new().route(
        "/api",
        get(move || {
            let body = body.clone();
            async move {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/rss+xml")],
                    body,
                )
            }
        }),
    )
}

#[tokio::test]
async fn sabnzbd_conforms() {
    let mock = SabnzbdMock::new();
    let (sab, _sab_server) = serve_loopback(mock.router()).await.expect("mock serves");
    let (indexer, _indexer_server) = serve_loopback(feed(&format!("{sab}/nzb/good")))
        .await
        .expect("feed serves");
    let dir = ScratchDir::new("source-sabnzbd");
    let mount = dir.join("complete");
    let policy = UsenetPolicy::v2_defaults();
    let queue = SabnzbdQueue::new(
        SabnzbdClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            &sab,
            "SABKEY",
            3,
            Duration::from_millis(1),
        ),
        &sab,
        "SABKEY",
        mount.clone(),
        policy.clone(),
    );
    let newznab = NewznabIndexer::new(
        vec![NewznabIndexerEntry {
            client: newznab_indexers().client("dummy", "Dummy", &format!("{indexer}/api"), "NZKEY"),
            id: "dummy".to_owned(),
            name: "Dummy".to_owned(),
            categories: vec![3040],
            enabled: true,
            priority: 1,
            limit: 100,
        }],
        WAIT,
        WAIT,
    );
    let journal = journal_with_task("t-sab", "Portishead", "Dummy").await;
    let source = Arc::new(UsenetSource::new(
        UsenetQueue::Sabnzbd(Arc::new(queue)).into(),
        vec![Arc::new(newznab)],
        policy,
        journal.clone(),
        None,
        no_targets(&journal).await,
    ));
    conforms(source, SourceTag::Usenet, "t-sab", |handle| {
        // SABnzbd finishes the job into its complete folder.
        std::fs::create_dir_all(mount.join(&handle.job_name)).expect("job folder");
        mock.state().queue_slots.clear();
        mock.history_job(
            &handle.nzo_id,
            &handle.job_name,
            "Completed",
            &format!("/data/Downloads/complete/{}", handle.job_name),
            314_572_800,
            "",
        );
    })
    .await;
}

/// The Usenet clients as the saved settings build them: NZBGet's
/// mock, SABnzbd's mock, and an indexer whose one release links to an NZB
/// on NZBGet's mock. Answers the client set and the scratch folder.
struct UsenetRig {
    settings: droppedneedle_kernel::runtime_config::ConfigStore,
    dir: PathBuf,
    nzbget: NzbgetMock,
    nzbget_base: String,
    sab: SabnzbdMock,
    sab_base: String,
    _servers: Vec<droppedneedle_testkit::usenet::ServerGuard>,
}

impl UsenetRig {
    async fn new(dir: &Path) -> Self {
        let nzbget = NzbgetMock::new();
        let (nzbget_base, nzbget_server) = serve_loopback(nzbget.router())
            .await
            .expect("nzbget serves");
        let sab = SabnzbdMock::new();
        let (sab_base, sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
        let (indexer, indexer_server) = serve_loopback(feed(&format!("{nzbget_base}/nzb/good")))
            .await
            .expect("feed serves");
        let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
            .expect("settings open");
        settings
            .save_indexer_blocking(
                droppedneedle_kernel::runtime_config::secret_sections::NewznabIndexer {
                    name: "Dummy".to_owned(),
                    url: format!("{indexer}/api"),
                    api_key: "NZKEY".into(),
                    categories: vec![3040],
                    enabled: true,
                    ..Default::default()
                },
            )
            .expect("indexer saves");
        for folder in ["sab", "nzbget"] {
            std::fs::create_dir_all(dir.join(folder)).expect("downloads folder");
        }
        UsenetRig {
            settings,
            dir: dir.to_path_buf(),
            nzbget,
            nzbget_base,
            sab,
            sab_base,
            _servers: vec![nzbget_server, sab_server, indexer_server],
        }
    }

    /// Save the Usenet clients: NZBGet at its mock while `nzbget` is set
    /// (turned on when true), and SABnzbd at `sab` while it is set.
    fn save(&self, nzbget: Option<bool>, sab: Option<(&str, bool)>) {
        use droppedneedle_kernel::runtime_config::secret_sections::{
            DownloadClients, NzbgetConnection, SabnzbdConnection,
        };
        let mount = |folder: &str| self.dir.join(folder).display().to_string();
        self.settings
            .save_secret_blocking(DownloadClients {
                sabnzbd: SabnzbdConnection {
                    enabled: sab.is_some_and(|(_, on)| on),
                    url: sab.map(|(url, _)| url.to_owned()).unwrap_or_default(),
                    api_key: "SABKEY".into(),
                    downloads_mount: mount("sab"),
                    ..Default::default()
                },
                nzbget: NzbgetConnection {
                    enabled: nzbget == Some(true),
                    url: nzbget.map(|_| self.nzbget_base.clone()).unwrap_or_default(),
                    username: String::new(),
                    downloads_mount: mount("nzbget"),
                    ..Default::default()
                },
            })
            .expect("download clients save");
    }

    /// NZBGet finishes job 1 as `job_name`, one file in its folder.
    fn finish(&self, job_name: &str) -> PathBuf {
        let job = self.dir.join("nzbget").join(job_name);
        std::fs::create_dir_all(&job).expect("job folder");
        std::fs::write(job.join("track.flac"), b"FLAC").expect("track");
        self.nzbget.state().groups.clear();
        self.nzbget.history_job(
            1,
            job_name,
            "SUCCESS/ALL",
            &format!("/downloads/completed/{job_name}"),
            4,
        );
        job
    }
}

/// A job NZBGet took stays with NZBGet once SABnzbd is turned on too:
/// new jobs go to SABnzbd, the NZBGet job is polled and lands from
/// NZBGet's folder. Once NZBGet is no longer set up at all, its job moves
/// on (to be fetched again) without counting against the release.
#[tokio::test]
async fn a_usenet_job_stays_with_the_client_that_took_it() {
    use droppedneedle_acquire::clients::LiveClients;
    use droppedneedle_acquire::downloads::SourceError;
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::wiring::ClientLives;

    let journal = journal_with_task("t-switch", "Portishead", "Dummy").await;
    let dir = journal
        .db()
        .path()
        .parent()
        .expect("scratch dir")
        .to_path_buf();
    let rig = UsenetRig::new(&dir).await;
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    let clients = LiveClients::new(
        http.no_redirect().clone(),
        http.same_host_redirects().clone(),
        http.public_no_redirect().clone(),
        newznab_indexers(),
        ClientLives::new(&rig.settings),
        dir.join("slskd"),
        journal.clone(),
        no_targets(&journal).await,
        crate::common::bundles::idle_host_over(journal.db()).await,
        droppedneedle_acquire::test_support::deemix_wiring(
            &rig.settings,
            journal.db().clock().clone(),
        )
        .expect("deemix wiring"),
    );
    let usenet = || {
        clients
            .current()
            .sources
            .iter()
            .find(|source| source.tag() == SourceTag::Usenet)
            .cloned()
            .expect("a Usenet source")
    };

    rig.save(Some(true), None);
    let handle = usenet().enqueue("t-switch", 0).await.expect("enqueues");
    assert_eq!(handle.nzo_id, "1", "NZBGet took it: {handle:?}");

    rig.save(Some(true), Some((&rig.sab_base, true)));
    let job = rig.finish(&handle.job_name);
    let source = usenet();
    let progress = source.poll(&handle).await.expect("polls");
    assert!(
        progress.all_terminal && progress.all_succeeded,
        "{progress:?}"
    );
    let landed = source.landed(&handle).await.expect("lands");
    let files: Vec<_> = landed.files.iter().map(|file| file.path.clone()).collect();
    assert_eq!(files, [job]);
    assert!(
        landed
            .mounts
            .iter()
            .all(|mount| mount.path() == dir.join("nzbget")),
        "{:?}",
        landed.mounts
    );

    journal
        .run("test.seed", |store| {
            store.insert_task(
                &NewTask {
                    id: "t-next".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_title: "Dummy".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_700_000_000.0,
            )
        })
        .await
        .expect("task inserts");
    let next = source.enqueue("t-next", 0).await.expect("enqueues");
    assert_eq!(next.nzo_id, "nzo-test-1", "SABnzbd took it: {next:?}");
    rig.sab
        .queue_job(&next.nzo_id, &next.job_name, "Queued", "10", "10", "0");
    let parked = source.poll(&next).await.expect("SABnzbd queue reads");
    assert!(parked.queued_at_client && !parked.has_active_transfer);
    let absent = SourceHandle {
        nzo_id: "nzo-absent".into(),
        job_name: "absent-job".into(),
        ..next.clone()
    };
    assert!(
        !source
            .poll(&absent)
            .await
            .expect("idle poll")
            .queued_at_client
    );

    rig.save(None, Some((&rig.sab_base, true)));
    let source = usenet();
    let gone = source.poll(&handle).await;
    assert!(
        matches!(
            gone,
            Err(SourceError::Rejected {
                reason: Reason::MovedOn,
                ..
            })
        ),
        "{gone:?}"
    );
    assert!(source.discard(&handle).await.expect("nothing to discard"));
}

/// SABnzbd's job waits while SABnzbd, turned off with its URL still set,
/// refuses its polls; NZBGet's jobs are still polled and land meanwhile.
#[tokio::test]
async fn a_usenet_client_that_is_down_holds_up_only_its_own_jobs() {
    use droppedneedle_acquire::downloads::{AttemptState, TaskStatus};

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let rig = UsenetRig::new(&dir).await;
    // A refused key is not retried, and the poll reads it as a client
    // that is not answering.
    for _ in 0..4 {
        rig.sab.statuses().answer_next(401, None);
    }
    rig.save(Some(true), Some((&rig.sab_base, false)));
    rig.finish("droppedneedle-t-nzb-0");
    // The SABnzbd task is the older row, so its poll comes first.
    for (task_id, nzo_id) in [("t-sab", "SABnzbd_nzo_old"), ("t-nzb", "1")] {
        let task = NewTask {
            id: task_id.to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "Portishead".to_owned(),
            album_title: "Dummy".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let handle = SourceHandle {
            job_name: format!("droppedneedle-{task_id}-0"),
            nzo_id: nzo_id.to_owned(),
            ..SourceHandle::new(SourceTag::Usenet)
        };
        let handle = serde_json::to_string(&handle).expect("handle encodes");
        journal
            .run("test.seed", move |store| {
                store.insert_task(&task, 1_700_000_000.0)?;
                store.transition_task(&task.id, TaskStatus::Downloading, 1_700_000_000.0, None)?;
                store.insert_attempt(
                    &format!("{}-a0", task.id),
                    &task.id,
                    "usenet",
                    0,
                    &format!("droppedneedle-{}-0", task.id),
                    &handle,
                    AttemptState::InUse,
                    1_700_000_000.0,
                )
            })
            .await
            .expect("download seeds");
    }
    let (worker, _) = crate::common::acquire::worker_over(
        &db,
        journal.clone(),
        &rig.settings,
        dir.join("slskd"),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    worker.run_once(1).await;
    worker.wait_for_landings().await;

    let status = |task_id: &'static str| {
        let journal = journal.clone();
        async move {
            journal
                .read_task(task_id)
                .await
                .expect("task reads")
                .expect("task exists")
                .status
        }
    };
    assert_eq!(status("t-sab").await, TaskStatus::Downloading, "it waits");
    assert!(
        !rig.nzbget.calls_to("history").is_empty(),
        "NZBGet's job is polled"
    );
    assert_ne!(
        status("t-nzb").await,
        TaskStatus::Downloading,
        "NZBGet's job moved on to its landing"
    );
}

/// A native indexer's release is fetched through that indexer's client, so
/// the source's grab reaches the cap its answers report.
#[tokio::test]
async fn a_usenet_pick_grabs_through_its_indexer() {
    let mock = SabnzbdMock::new();
    let (sab, _sab_server) = serve_loopback(mock.router()).await.expect("mock serves");
    let body = format!(
        r#"<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>
  <newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="0" grabMax="1"/>
  <item>
   <title>Portishead - Dummy (1994) [FLAC]</title>
   <guid>dummy-flac</guid>
   <enclosure url="{sab}/nzb/good" length="314572800" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="314572800"/>
   <newznab:attr name="files" value="12"/>
  </item>
 </channel>
</rss>"#
    );
    let (indexer, _indexer_server) = serve_loopback(Router::new().route(
        "/api",
        get(move || {
            let body = body.clone();
            async move { body }
        }),
    ))
    .await
    .expect("feed serves");
    let dir = ScratchDir::new("source-grab");
    let policy = UsenetPolicy::v2_defaults();
    let queue = SabnzbdQueue::new(
        SabnzbdClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            &sab,
            "SABKEY",
            3,
            Duration::from_millis(1),
        ),
        &sab,
        "SABKEY",
        dir.join("complete"),
        policy.clone(),
    );
    let client = newznab_indexers().client("dummy", "Dummy", &format!("{indexer}/api"), "NZKEY");
    let journal = journal_with_task("t-grab", "Portishead", "Dummy").await;
    let source = UsenetSource::new(
        UsenetQueue::Sabnzbd(Arc::new(queue)).into(),
        vec![Arc::new(NewznabIndexer::new(
            vec![NewznabIndexerEntry {
                client: client.clone(),
                id: "dummy".to_owned(),
                name: "Dummy".to_owned(),
                categories: vec![3040],
                enabled: true,
                priority: 1,
                limit: 100,
            }],
            WAIT,
            WAIT,
        ))],
        policy,
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    source.enqueue("t-grab", 0).await.expect("enqueues");
    assert_eq!(mock.state().add_file_requests.len(), 1);
    let next = client.search("Portishead", &[], 0, 100, USER).await;
    assert!(
        matches!(
            next,
            Err(droppedneedle_providers::newznab::NewznabError::Provider(
                droppedneedle_providers::ProviderError::RateLimited { .. }
            ))
        ),
        "the grab counted against the cap: {next:?}"
    );
}

/// A copy an upgrade's landing turned down as not better than the
/// library's is not fetched again by the next automatic look for that
/// album, which takes another; a manual search still lists it, marked.
#[tokio::test]
async fn a_copy_turned_down_as_not_better_is_not_picked_again() {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_acquire::downloads::state::{AttemptState, TaskStatus};
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::search_jobs::candidates::CandidateNoteCode;
    use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};
    use droppedneedle_acquire::usenet::newznab::usenet_identity;

    const SIZE: u64 = 314_572_800;
    let mock = SabnzbdMock::new();
    let (sab, _sab_server) = serve_loopback(mock.router()).await.expect("mock serves");
    let item = |title: &str, guid: &str| {
        format!(
            r#"<item><title>{title}</title><guid>{guid}</guid>
   <enclosure url="{sab}/nzb/good" length="{SIZE}" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="{SIZE}"/>
   <newznab:attr name="files" value="12"/></item>"#
        )
    };
    let body = format!(
        r#"<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>{}{}</channel>
</rss>"#,
        item("Portishead - Dummy (1994) [FLAC]", "seen"),
        item("Portishead - Dummy (1994) [FLAC] [Remaster]", "fresh"),
    );
    let (indexer, _indexer_server) = serve_loopback(Router::new().route(
        "/api",
        get(move || {
            let body = body.clone();
            async move { body }
        }),
    ))
    .await
    .expect("feed serves");
    let dir = ScratchDir::new("source-turned-down");
    let policy = UsenetPolicy::v2_defaults();
    let queue = SabnzbdQueue::new(
        SabnzbdClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            &sab,
            "SABKEY",
            3,
            Duration::from_millis(1),
        ),
        &sab,
        "SABKEY",
        dir.join("complete"),
        policy.clone(),
    );
    let seen = usenet_identity("Portishead - Dummy (1994) [FLAC]", SIZE);
    let fresh = usenet_identity("Portishead - Dummy (1994) [FLAC] [Remaster]", SIZE);
    let journal = journal_with_task("t-earlier", "Portishead", "Dummy").await;
    let handle = serde_json::to_string(&SourceHandle {
        release_identity: seen.clone(),
        ..SourceHandle::new(SourceTag::Usenet)
    })
    .expect("handle encodes");
    journal
        .run("test.seed_turned_down", move |store| {
            store.insert_task(
                &NewTask {
                    id: "t-next".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_title: "Dummy".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "upgrade".to_owned(),
                    retry_count: 0,
                },
                1_700_000_100.0,
            )?;
            store.insert_attempt(
                "a-earlier",
                "t-earlier",
                "usenet",
                0,
                "droppedneedle-t-earlier-0",
                &handle,
                AttemptState::Complete,
                1_700_000_000.0,
            )?;
            store.record_import_decision(&ImportDecisionRow {
                task_id: "t-earlier".to_owned(),
                attempt_id: Some("a-earlier".to_owned()),
                outcome: ImportOutcome::Rejected,
                reason_code: Some(Reason::NotAnUpgrade),
                checks_json: "[]".to_owned(),
                missing_positions: "[]".to_owned(),
                decided_at: 1_700_000_050.0,
                ..Default::default()
            })?;
            store.transition_task("t-earlier", TaskStatus::Failed, 1_700_000_050.0, None)
        })
        .await
        .expect("seeds");
    let client = newznab_indexers().client("dummy", "Dummy", &format!("{indexer}/api"), "NZKEY");
    let source = UsenetSource::new(
        UsenetQueue::Sabnzbd(Arc::new(queue)).into(),
        vec![Arc::new(NewznabIndexer::new(
            vec![NewznabIndexerEntry {
                client,
                id: "dummy".to_owned(),
                name: "Dummy".to_owned(),
                categories: vec![3040],
                enabled: true,
                priority: 1,
                limit: 100,
            }],
            WAIT,
            WAIT,
        ))],
        policy,
        journal.clone(),
        None,
        no_targets(&journal).await,
    );

    let picked = source.enqueue("t-next", 0).await.expect("enqueues");
    assert_eq!(
        picked.release_identity, fresh,
        "the next look takes another copy"
    );

    let listed = source
        .search(&album("Portishead", "Dummy"))
        .await
        .expect("searches");
    let jobs = JobStore::new(journal.db().clone());
    jobs.insert(NewJob {
        id: "job-1".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        year: None,
        release_group_mbid: Some("rg-1".to_owned()),
        release_mbid: None,
    })
    .await
    .expect("job inserts");
    let payload = JobPayload {
        candidates: listed,
        ..JobPayload::default()
    };
    assert!(
        jobs.finish("job-1", JobStatus::Completed, payload, None)
            .await
            .expect("job finishes")
    );
    let stored = jobs.get("job-1").await.expect("job reads").expect("job");
    let candidates = JobPayload::decode(&stored.blob)
        .expect("payload")
        .candidates;
    let offered = candidates
        .iter()
        .find(|candidate| candidate.view.title == "Portishead - Dummy (1994) [FLAC]")
        .expect("a person is still offered the copy");
    assert_eq!(
        offered.view.note.code,
        CandidateNoteCode::TurnedDownBefore,
        "{:?}",
        offered.view.note
    );
}

/// A pack of albums whose title names the album, and no edition marker such
/// as "discography" or "box set", ties with the right release on title, and
/// the indexer lists it first. The right release reports 45 files (the audio,
/// PAR2 files and RAR volumes), a count that fits no ten-track list, and the
/// indexer sends none for the pack. The search lists the album before it,
/// which is the order the automatic pick and the search review follow, and
/// the pack is still there to pick. A release far larger than the album can
/// be in any format is listed last, refused for that reason, for a person to
/// pick.
#[tokio::test]
async fn a_pack_listed_first_comes_after_the_album_it_ties_with() {
    use droppedneedle_acquire::downloads::plan::ExpectedTrack;
    use droppedneedle_acquire::search_jobs::candidates::{CandidateRefusal, CandidateTier};

    const MIB: u64 = 1024 * 1024;
    let mock = SabnzbdMock::new();
    let (sab, _sab_server) = serve_loopback(mock.router()).await.expect("mock serves");
    let item = |title: &str, size: u64, files: Option<u32>| {
        let files = files
            .map(|files| format!(r#"<newznab:attr name="files" value="{files}"/>"#))
            .unwrap_or_default();
        format!(
            r#"<item><title>{title}</title><guid>{title}</guid>
   <enclosure url="{sab}/nzb/good" length="{size}" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="{size}"/>{files}</item>"#
        )
    };
    let body = format!(
        r#"<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>{}{}{}</channel>
</rss>"#,
        item("Portishead - Dummy [WEB] [FLAC]", 9000 * MIB, None),
        item(
            "Portishead - Dummy + Third + Portishead [FLAC]",
            1100 * MIB,
            None,
        ),
        item("Portishead - Dummy (1994) [FLAC]", 340 * MIB, Some(45)),
    );
    let (indexer, _indexer_server) = serve_loopback(Router::new().route(
        "/api",
        get(move || {
            let body = body.clone();
            async move { body }
        }),
    ))
    .await
    .expect("feed serves");
    let dir = ScratchDir::new("source-pack-order");
    let journal = journal_with_task("t-pack", "Portishead", "Dummy").await;
    let client = newznab_indexers().client("dummy", "Dummy", &format!("{indexer}/api"), "NZKEY");
    let source = source_over(
        &journal,
        sab_queue(&sab, &dir).into(),
        vec![("dummy", client, 1)],
    )
    .await;

    // Ten tracks of four minutes: about 40 minutes of music.
    let mut target = album("Portishead", "Dummy");
    target.tracklist = (1..=10)
        .map(|number| ExpectedTrack {
            track_number: number,
            disc_number: 1,
            duration_seconds: Some(240.0),
            recording_mbid: None,
            title: None,
            release_track_mbid: None,
            isrcs: Vec::new(),
        })
        .collect();
    let listed = source.search(&target).await.expect("searches");
    let titles: Vec<&str> = listed
        .iter()
        .map(|candidate| candidate.view.title.as_str())
        .collect();
    assert_eq!(
        titles,
        [
            "Portishead - Dummy (1994) [FLAC]",
            "Portishead - Dummy + Third + Portishead [FLAC]",
            "Portishead - Dummy [WEB] [FLAC]",
        ]
    );
    assert!(
        listed[..2].iter().all(|candidate| !candidate.is_refused()),
        "the size only orders what the album can weigh: the download settings set no limit"
    );
    assert_eq!(listed[2].view.tier, CandidateTier::Refused);
    assert_eq!(
        listed[2].view.refusal,
        vec![CandidateRefusal::TooLargeForAlbum],
        "nothing weighs 9000 MiB at 40 minutes, in any format"
    );
}

/// The indexers are asked as a person's search would ask them.
const USER: RequestPriority = RequestPriority::UserInitiated;

/// The providers' Newznab indexers over real HTTP to loopback, unpaced.
fn newznab_indexers() -> NewznabIndexers {
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    Providers::unpaced_at(
        Arc::new(droppedneedle_providers::ReqwestWire::new(&http)),
        ProviderEndpoints::closed(),
    )
    .newznab
}

fn album(artist: &str, title: &str) -> SearchTarget {
    SearchTarget {
        artist: artist.to_owned(),
        album_title: title.to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    }
}

/// An indexer that can answer finds releases, every one tagged Usenet and
/// carrying an NZB link.
async fn answers(who: &str, indexer: &dyn Indexer) {
    let target = album("Radiohead", "In Rainbows");
    let search = indexer.search(&IndexerQuery::Album(&target), USER).await;
    assert!(search.complete, "{who}: a healthy indexer is complete");
    assert!(!search.hits.is_empty(), "{who}: the indexer answers");
    for hit in &search.hits {
        assert_eq!(hit.source, SourceTag::Usenet, "{who}");
        assert!(!hit.usenet.nzb_url.is_empty(), "{who}: {:?}", hit.usenet);
    }
}

/// The client a direct NZB fetch goes through: it follows no redirect.
fn grab_http() -> reqwest::Client {
    droppedneedle_kernel::http_client::HttpClientFactory::new()
        .expect("http client factory")
        .no_redirect()
        .clone()
}

/// The client a public-only NZB hop goes through: no redirect, public only.
fn public_grab_http() -> reqwest::Client {
    droppedneedle_kernel::http_client::HttpClientFactory::new()
        .expect("http client factory")
        .public_no_redirect()
        .clone()
}

/// A refused key is no releases and marks the search incomplete.
async fn refused(who: &str, indexer: &dyn Indexer) {
    let target = album("Radiohead", "In Rainbows");
    let search = indexer.search(&IndexerQuery::Album(&target), USER).await;
    assert!(
        search.hits.is_empty() && !search.complete,
        "{who}: a refused key finds nothing and is incomplete"
    );
}

/// A 429 is no releases and incomplete, and the indexer sits out for the
/// `Retry-After` it was given.
async fn limited(who: &str, indexer: &dyn Indexer, searches: impl Fn() -> usize) {
    let target = album("Radiohead", "In Rainbows");
    let first = indexer.search(&IndexerQuery::Album(&target), USER).await;
    assert!(
        first.hits.is_empty() && !first.complete,
        "{who}: a 429 finds nothing and is incomplete"
    );
    let asked = searches();
    assert!(asked > 0, "{who}: the indexer was asked");
    let second = indexer.search(&IndexerQuery::Album(&target), USER).await;
    assert!(
        second.hits.is_empty() && !second.complete,
        "{who}: a limited indexer finds nothing and stays incomplete"
    );
    assert_eq!(
        searches(),
        asked,
        "{who}: Retry-After keeps the indexer out"
    );
}

/// An indexer, its mock's call log, and the mock's server task.
type Rig<I, M> = (I, M, droppedneedle_testkit::usenet::ServerGuard);

async fn newznab_on(scenario: NewznabScenario) -> Rig<NewznabIndexer, NewznabMock> {
    let mock = NewznabMock::new();
    let (base, server) = serve_loopback(mock.router(scenario))
        .await
        .expect("mock serves");
    let indexer = NewznabIndexer::new(
        vec![NewznabIndexerEntry {
            client: newznab_indexers().client("nz", "NZ", &format!("{base}/api"), "NZKEY"),
            id: "nz".to_owned(),
            name: "NZ".to_owned(),
            categories: vec![3040],
            enabled: true,
            priority: 1,
            limit: 100,
        }],
        WAIT,
        WAIT,
    );
    (indexer, mock, server)
}

async fn prowlarr_on(scenario: ProwlarrScenario) -> Rig<ProwlarrIndexer, ProwlarrMock> {
    let mock = ProwlarrMock::new();
    let (base, server) = serve_loopback(mock.router(scenario))
        .await
        .expect("mock serves");
    let indexer = ProwlarrIndexer::new(
        Some(ProwlarrClient::new(
            reqwest::Client::new(),
            &base,
            "PRKEY",
            "prowlarr",
        )),
        vec![3040],
        true,
        WAIT,
        Duration::ZERO,
        WAIT,
    );
    (indexer, mock, server)
}

/// Newznab and Prowlarr each answer, take a refused key as no releases,
/// and sit out a 429 for its `Retry-After`.
fn rejected_reason<T: std::fmt::Debug>(res: Result<T, SourceError>) -> Reason {
    match res {
        Err(SourceError::Rejected { reason, .. }) => reason,
        other => panic!("expected SourceError::Rejected, got {other:?}"),
    }
}

/// Nothing turned on is complete and empty; a silent indexer beats empty,
/// loses to a hit, and an empty search stays NoSource.
#[tokio::test]
async fn indexers_conform() {
    let (indexer, _, _server) = newznab_on(NewznabScenario::DrunkenSlug).await;
    answers("newznab", &indexer).await;
    let (indexer, _, _server) = newznab_on(NewznabScenario::AuthError).await;
    refused("newznab", &indexer).await;
    let (indexer, mock, _server) = newznab_on(NewznabScenario::Http429).await;
    limited("newznab", &indexer, || mock.calls().len()).await;

    let (indexer, _, _server) = prowlarr_on(ProwlarrScenario::default()).await;
    answers("prowlarr", &indexer).await;
    let (indexer, _, _server) = prowlarr_on(ProwlarrScenario {
        auth_fail: true,
        ..ProwlarrScenario::default()
    })
    .await;
    refused("prowlarr", &indexer).await;
    let (indexer, mock, _server) = prowlarr_on(ProwlarrScenario {
        search_429: true,
        ..ProwlarrScenario::default()
    })
    .await;
    limited("prowlarr", &indexer, || mock.calls().len()).await;

    // Nothing turned on is complete and empty, for both indexers, with no server.
    let target = album("Radiohead", "In Rainbows");
    let empty_newznab = NewznabIndexer::new(Vec::new(), WAIT, WAIT);
    let empty_prowlarr = ProwlarrIndexer::new(None, vec![3040], false, WAIT, Duration::ZERO, WAIT);
    for (who, indexer) in [
        ("newznab none", &empty_newznab as &dyn Indexer),
        ("prowlarr none", &empty_prowlarr as &dyn Indexer),
    ] {
        let search = indexer.search(&IndexerQuery::Album(&target), USER).await;
        assert!(search.hits.is_empty() && search.complete, "{who}");
    }

    // UsenetSource search and enqueue with a fake indexer: silent + empty,
    // silent + hit and all empty.
    use droppedneedle_acquire::usenet::indexer::IndexerSearch;
    use droppedneedle_acquire::usenet::newznab::{IndexerResult, UsenetRelease};
    struct FakeIndexer(Vec<IndexerResult>, bool);
    impl Indexer for FakeIndexer {
        fn search<'a>(
            &'a self,
            _: &'a IndexerQuery<'a>,
            _: RequestPriority,
        ) -> futures_util::future::BoxFuture<'a, IndexerSearch> {
            let (hits, complete) = (self.0.clone(), self.1);
            Box::pin(async move { IndexerSearch { hits, complete } })
        }
    }
    let (sab_base, _sab_server) = serve_loopback(SabnzbdMock::new().router())
        .await
        .expect("sab");
    let sab_dir = ScratchDir::new("usenet-fake-indexer");
    let hit = IndexerResult {
        source: SourceTag::Usenet,
        usenet: UsenetRelease {
            indexer_id: "fake".into(),
            indexer_name: "Fake".into(),
            guid: "g1".into(),
            title: "Radiohead - In Rainbows [FLAC]".into(),
            nzb_url: "https://example.test/in-rainbows.nzb".into(),
            size_bytes: 300_000_000,
            category_ids: vec![3040],
            grabs: None,
            files: None,
            usenet_date: None,
            password: 0,
        },
    };
    let mk = |hits, complete| -> Arc<dyn Indexer> { Arc::new(FakeIndexer(hits, complete)) };
    let journal = journal_with_task("t-fake", "Radiohead", "In Rainbows").await;
    let targets = no_targets(&journal).await;
    for (label, indexers, expected) in [
        (
            "silent + empty",
            vec![mk(vec![], false), mk(vec![], true)],
            Some(Reason::SourceUnanswered),
        ),
        (
            "silent + hit",
            vec![mk(vec![], false), mk(vec![hit], true)],
            None,
        ),
        ("all empty", vec![mk(vec![], true)], Some(Reason::NoSource)),
    ] {
        let source = UsenetSource::new(
            sab_queue(&sab_base, &sab_dir).into(),
            indexers,
            test_policy(),
            journal.clone(),
            None,
            targets.clone(),
        );
        let (s, e) = (
            source.search(&target).await,
            source.enqueue("t-fake", 0).await,
        );
        match expected {
            None => assert!(s.is_ok_and(|h| !h.is_empty()) && e.is_ok(), "{label}"),
            Some(Reason::SourceUnanswered) => {
                assert_eq!(rejected_reason(s), Reason::SourceUnanswered, "{label}");
                assert_eq!(rejected_reason(e), Reason::SourceUnanswered, "{label}");
            }
            Some(r) => {
                assert!(s.is_ok_and(|h| h.is_empty()), "{label}");
                assert_eq!(rejected_reason(e), r, "{label}");
            }
        }
    }
}

/// slskd and Prowlarr take their key in a header and SABnzbd in the query,
/// which a redirect to another address would carry there. A redirect on the same host (a path
/// moved) is followed with the key; one to another host or port is an
/// error that names the URL to set, and nothing is sent where it points.
/// slskd and SABnzbd are built as the acquisition clients build them from
/// the saved settings, Prowlarr over the factory's same-host client.
#[tokio::test]
async fn a_redirect_takes_no_key_elsewhere() {
    use droppedneedle_acquire::client_error::ClientError;
    use droppedneedle_acquire::clients::LiveClients;
    use droppedneedle_acquire::wiring::ClientLives;

    let elsewhere = MockSlskd::start().await.expect("mock starts");
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    // The same server under another host name, and another server.
    let away = |base: &str, path: &str| {
        let port = reqwest::Url::parse(base)
            .expect("base parses")
            .port()
            .expect("port");
        [
            format!("http://localhost:{port}{path}"),
            format!("{}{path}", elsewhere.base_url()),
        ]
    };

    let slskd = MockSlskd::start().await.expect("mock starts");
    slskd.set_expected_api_key(Some(MOCK_API_KEY));
    let db = AcquireDb::scratch().expect("scratch db");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings open");
    crate::common::acquire::save_slskd(&settings, &slskd.base_url());
    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    crate::common::acquire::save_sabnzbd(&settings, &sab_base, &dir.join("sab"));
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let clients = LiveClients::new(
        http.no_redirect().clone(),
        http.same_host_redirects().clone(),
        http.public_no_redirect().clone(),
        Providers::closed().newznab,
        ClientLives::new(&settings),
        dir.join("slskd"),
        journal.clone(),
        no_targets(&journal).await,
        crate::common::bundles::idle_host_over(&db).await,
        droppedneedle_acquire::test_support::deemix_wiring(&settings, db.clock().clone())
            .expect("deemix wiring"),
    );
    let repo = clients
        .current()
        .probe_inputs
        .slskd
        .clone()
        .expect("slskd is set up");
    slskd
        .statuses()
        .redirect_next(&format!("{}/api/v0/application", slskd.base_url()));
    let health = repo.health_check().await;
    assert!(health.ok, "a path moved on slskd: {}", health.message);
    for target in away(&slskd.base_url(), "/api/v0/application") {
        slskd.statuses().redirect_next(&target);
        let health = repo.health_check().await;
        assert!(!health.ok, "{target}: {}", health.message);
        assert!(health.message.contains("redirect"), "{}", health.message);
    }

    let queue = clients
        .current()
        .probe_inputs
        .sabnzbd
        .clone()
        .expect("SABnzbd is set up");
    let health = queue.health_check().await;
    assert_eq!(health.status, "ok", "SABnzbd answers: {}", health.message);
    for target in away(&sab_base, "/api") {
        sab.statuses().redirect_next(&target);
        let health = queue.health_check().await;
        assert_ne!(health.status, "ok", "{target}: {}", health.message);
        assert!(health.message.contains("redirect"), "{}", health.message);
    }

    let prowlarr = ProwlarrMock::new();
    let (base, _server) = serve_loopback(prowlarr.router(ProwlarrScenario::default()))
        .await
        .expect("mock serves");
    let client = ProwlarrClient::new(
        http.same_host_redirects().clone(),
        &base,
        "PRKEY",
        "prowlarr",
    );
    prowlarr
        .statuses()
        .redirect_next(&format!("{base}/api/v1/indexer"));
    client
        .list_indexers(WAIT)
        .await
        .expect("a path moved on Prowlarr is followed");
    for target in away(&base, "/api/v1/indexer") {
        prowlarr.statuses().redirect_next(&target);
        let error = client
            .list_indexers(WAIT)
            .await
            .expect_err("a redirect elsewhere is no answer");
        assert!(
            matches!(error, ClientError::Redirected { status: 302, .. }),
            "{target}: {error:?}"
        );
    }
    assert_eq!(
        elsewhere.statuses().requests(),
        0,
        "no request followed a redirect to another port"
    );
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("plugin folder");
    for entry in std::fs::read_dir(from).expect("example reads") {
        let entry = entry.expect("entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("example copies");
        }
    }
}

/// A plugin indexer that feeds Usenet: one release with an NZB link and
/// one without.
const USENET_FEED_MANIFEST: &str = r#"[plugin]
name = "usenet-feed"
display_name = "Usenet feed"
version = "1.0.0"
api_version = 2
entrypoint = "plugin:UsenetFeed"
capabilities = ["indexer"]
description = "Answers one NZB release."
author = "DroppedNeedle tests"

[[capability]]
id = "indexer"
target_source = "usenet"
"#;

const USENET_FEED_PLUGIN: &str = r#"from droppedneedle_plugin import IndexerResult, PluginSearchResult, ServiceStatus


class UsenetFeed:
    def __init__(self, context):
        self.ctx = context

    @property
    def indexer_name(self) -> str:
        return "plugin:usenet-feed"

    def is_configured(self) -> bool:
        return True

    async def health_check(self) -> ServiceStatus:
        return ServiceStatus(status="ok")

    async def search_album(
        self, artist_name, album_title, year=None, track_count=None, *, timeout=30.0, release_group_mbid
    ):
        if album_title == "Boom":
            raise RuntimeError("usenet feed down")
        return [
            IndexerResult(
                source="usenet",
                plugin=PluginSearchResult(
                    title=f"{artist_name} - {album_title} [FLAC]"
                    + (f" {release_group_mbid}" if release_group_mbid else ""),
                    size_bytes=314572800,
                    payload=f"feed-1:{release_group_mbid}" if release_group_mbid else "feed-1",
                    nzb_url="http://127.0.0.1:9/nzb/feed-1",
                ),
            ),
            IndexerResult(
                source="usenet",
                plugin=PluginSearchResult(title="No link", size_bytes=1, payload="feed-2"),
            ),
        ]

    async def search_track(self, artist_name, track_title, album_title=None, duration_seconds=None, *, timeout=30.0):
        return []
"#;

/// A plugin client whose every poll fails with the same text, saying the
/// fault its handle's token names (`local`, `source`), or saying nothing.
const FAULT_CLIENT_MANIFEST: &str = r#"[plugin]
name = "fault-client"
display_name = "Fault client"
version = "1.0.0"
api_version = 2
entrypoint = "plugin:FaultClient"
capabilities = ["download_client", "indexer"]
description = "Fails every poll."
author = "DroppedNeedle tests"

[[capability]]
id = "download_client"
source = "fault-client"
display_name = "Fault client"

[[capability]]
id = "indexer"
target_source = "plugin:fault-client"
"#;

const FAULT_CLIENT_PLUGIN: &str = r#"from droppedneedle_plugin import DownloadFailure, ServiceStatus, TaskHandle


class FaultClient:
    def __init__(self, context):
        self.ctx = context

    def is_configured(self) -> bool:
        return True

    async def health_check(self) -> ServiceStatus:
        return ServiceStatus(status="ok")

    async def search_album(self, artist_name, album_title, year=None, track_count=None, *, timeout=30.0):
        if album_title == "Boom":
            raise RuntimeError("plugin indexer down")
        return []

    async def enqueue(self, request) -> TaskHandle:
        return TaskHandle(plugin_token=request.payload)

    async def get_status(self, handle):
        if handle.plugin_token in ("local", "source"):
            raise DownloadFailure("disk full", fault=handle.plugin_token)
        raise RuntimeError("disk full")

    async def discard_client_artifacts(self, handle) -> bool:
        return True
"#;

/// The example plugin client and its paired indexer, a plugin indexer
/// feeding Usenet and a client that fails every poll, running, with one
/// file for "Test Artist - Fixtures" in the example's source folder.
struct PluginRig {
    _dir: ScratchDir,
    host: Arc<PluginHost>,
    downloads: PathBuf,
}

impl Drop for PluginRig {
    fn drop(&mut self) {
        let host = Arc::clone(&self.host);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { host.stop_all().await });
        }
    }
}

async fn plugin_rig() -> PluginRig {
    let dir = ScratchDir::new("source-plugin");
    for example in ["local-folder-client", "local-folder-indexer"] {
        copy_dir(
            &repo().join("examples/plugins").join(example),
            &dir.join("plugins").join(example),
        );
    }
    let feed = dir.join("plugins").join("usenet-feed");
    std::fs::create_dir_all(&feed).expect("plugin folder");
    std::fs::write(feed.join("plugin.toml"), USENET_FEED_MANIFEST).expect("manifest");
    std::fs::write(feed.join("plugin.py"), USENET_FEED_PLUGIN).expect("plugin");
    let faulty = dir.join("plugins").join("fault-client");
    std::fs::create_dir_all(&faulty).expect("plugin folder");
    std::fs::write(faulty.join("plugin.toml"), FAULT_CLIENT_MANIFEST).expect("manifest");
    std::fs::write(faulty.join("plugin.py"), FAULT_CLIENT_PLUGIN).expect("plugin");
    let config = Arc::new(
        ConfigStore::scratch(
            &dir.join("plugin-config"),
            Crypto::from_key_bytes(&[7u8; 32]).expect("key"),
        )
        .expect("config"),
    );
    crate::common::migrated_db(&dir.join("app.db"));
    let db = droppedneedle_kernel::db::Db::open_for_tests(&dir.join("app.db")).expect("db");
    let platform = crate::common::TestPlatform::on(&db, &dir).build().await;
    let library = crate::common::library::library_core(
        &platform,
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            db,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    );
    let source_dir = dir.join("music-source");
    std::fs::create_dir_all(&source_dir).expect("source folder");
    std::fs::write(source_dir.join("Test Artist - Fixtures.flac"), b"fLaC").expect("file");
    let downloads = dir.join("downloads");
    let source_text = source_dir.to_string_lossy().into_owned();
    let downloads_text = downloads.to_string_lossy().into_owned();
    // Every plugin is enabled before the one load, so the four Python
    // starts overlap instead of running one after another.
    for (name, settings) in [
        (
            "local-folder-indexer",
            vec![("source_dir", source_text.clone())],
        ),
        (
            "local-folder-client",
            vec![
                ("source_dir", source_text),
                ("downloads_dir", downloads_text),
            ],
        ),
        ("usenet-feed", Vec::new()),
        ("fault-client", Vec::new()),
    ] {
        let settings: HashMap<String, String> = settings
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        config
            .save_plugin_blocking(
                name,
                PluginConfig {
                    enabled: true,
                    settings,
                },
                &HashSet::new(),
            )
            .expect("plugin enabled");
    }
    let host = PluginHost::new(
        dir.join("plugins"),
        config,
        Arc::new(ProcessLauncher::new(
            repo().join("sdk/python"),
            platform.supervisor.clone(),
        )),
        droppedneedle_plugins::wiring::tick_store(&platform),
        library,
    );
    host.load_all();
    tokio::join!(
        running(&host, "local-folder-indexer"),
        running(&host, "local-folder-client"),
        running(&host, "usenet-feed"),
        running(&host, "fault-client"),
    );
    PluginRig {
        _dir: dir,
        host,
        downloads,
    }
}

/// Wait for `name` to answer its handshake. On a loaded host a Python
/// start can outrun the host's 15 seconds; the plugin is then restarted
/// after its backoff, so the wait is bounded in wall-clock time, not by the
/// handshake limit.
async fn running(host: &PluginHost, name: &str) {
    let deadline = std::time::Instant::now() + crate::common::PATIENCE;
    loop {
        let status = host.get(name).and_then(|plugin| plugin.runtime_status());
        if status
            .as_ref()
            .is_some_and(|status| status.state == RuntimeState::Running)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{name} never started: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The example client as a download source over `journal`.
async fn plugin_source(rig: &PluginRig, journal: Arc<Journal>) -> PluginDownloadSource {
    plugin_client(rig, "local-folder-client", journal).await
}

/// One running plugin client as a download source over `journal`.
async fn plugin_client(rig: &PluginRig, name: &str, journal: Arc<Journal>) -> PluginDownloadSource {
    PluginDownloadSource::new(
        rig.host.clone(),
        format!("plugin:{name}"),
        journal.clone(),
        ReleasePolicy {
            usenet: UsenetPolicy::v2_defaults(),
            ignored_terms: Vec::new(),
            required_terms: Vec::new(),
            auto_accept: 0.70,
            manual_min: 0.50,
        },
        no_targets(&journal).await,
    )
}

/// Plugins on one running host: the example client lands inside its own
/// folder, and a plugin indexer feeding Usenet keeps only what SABnzbd can
/// fetch. A plugin client says whose fault a failed download was, and the
/// worker believes it, never the text (all three say "disk full"): a
/// local failure moves to the next result with its release unblamed;
/// the source's, or one that says nothing, blocklists the release.
#[tokio::test]
async fn plugins_conform() {
    use droppedneedle_acquire::downloads::{AttemptState, TaskStatus};
    use droppedneedle_acquire::reason::Reason;

    let rig = plugin_rig().await;
    let journal = journal_with_task("t-plugin", "Test Artist", "Fixtures").await;
    let source = Arc::new(plugin_source(&rig, journal).await);
    conforms(
        source,
        SourceTag::plugin("local-folder-client"),
        "t-plugin",
        |_| {},
    )
    .await;
    assert!(
        rig.downloads
            .join("t-plugin/Test Artist - Fixtures.flac")
            .is_file()
    );

    // A refused release counts toward NothingAllowed only while untried; once
    // this download already tried it, failover ends as NoSource.
    let strict_journal = journal_with_task("t-refused", "Test Artist", "Fixtures").await;
    let strict = PluginDownloadSource::new(
        rig.host.clone(),
        "plugin:local-folder-client".to_owned(),
        strict_journal.clone(),
        ReleasePolicy {
            usenet: UsenetPolicy::v2_defaults(),
            ignored_terms: vec!["Fixtures".to_owned()],
            required_terms: Vec::new(),
            auto_accept: 0.70,
            manual_min: 0.50,
        },
        no_targets(&strict_journal).await,
    );
    assert_eq!(
        rejected_reason(strict.enqueue("t-refused", 0).await),
        Reason::NothingAllowed
    );
    let mut tried_handle = SourceHandle::new(SourceTag::plugin("local-folder-client"));
    tried_handle.release_identity = rig
        ._dir
        .join("music-source/Test Artist - Fixtures.flac")
        .to_string_lossy()
        .into_owned();
    let tried_json = serde_json::to_string(&tried_handle).expect("handle encodes");
    strict_journal
        .run("test.seed_tried", move |store| {
            store.insert_attempt(
                "t-refused-a0",
                "t-refused",
                "plugin:local-folder-client",
                0,
                "",
                &tried_json,
                AttemptState::Complete,
                1_700_000_000.0,
            )
        })
        .await
        .expect("tried attempt seeds");
    assert_eq!(
        rejected_reason(strict.enqueue("t-refused", 1).await),
        Reason::NoSource
    );

    // The plugin indexer feeding Usenet, on the same running host: only
    // the release SABnzbd can fetch comes back, and a failing plugin indexer
    // marks the search incomplete.
    let indexers = PluginIndexers::new(rig.host.clone());
    answers("plugin indexer", &indexers).await;
    let target = album("Radiohead", "In Rainbows");
    let search = indexers.search(&IndexerQuery::Album(&target), USER).await;
    assert!(search.complete);
    assert_eq!(
        search.hits.len(),
        1,
        "a release without an NZB link is dropped"
    );

    // PluginIndexers forwards the target's release-group MBID and the helper
    // passes it to an indexer whose signature accepts it. An older indexer
    // without the parameter still answers when the host sends one.
    let mut mbid_target = album("Radiohead", "In Rainbows");
    mbid_target.release_group_mbid = "mbid-123".to_owned();
    let with_mbid = indexers
        .search(&IndexerQuery::Album(&mbid_target), USER)
        .await;
    assert!(with_mbid.complete);
    assert_eq!(with_mbid.hits.len(), 1);
    assert_eq!(with_mbid.hits[0].usenet.guid, "feed-1:mbid-123");
    let older = rig
        .host
        .search_album(
            "plugin:local-folder-client",
            "Test Artist",
            "Fixtures",
            None,
            None,
            Some("mbid-old"),
        )
        .await;
    assert!(older.complete);
    assert_eq!(older.value.len(), 1);

    // A plugin download source passes its target's release-group MBID too.
    let mbid_journal = journal_with_task("t-mbid", "Radiohead", "In Rainbows").await;
    let mbid_source = PluginDownloadSource::new(
        rig.host.clone(),
        "usenet".to_owned(),
        mbid_journal.clone(),
        ReleasePolicy {
            usenet: UsenetPolicy::v2_defaults(),
            ignored_terms: Vec::new(),
            required_terms: Vec::new(),
            auto_accept: 0.70,
            manual_min: 0.50,
        },
        no_targets(&mbid_journal).await,
    );
    let listed = mbid_source
        .search(&mbid_target)
        .await
        .expect("plugin source searches");
    assert!(
        listed
            .iter()
            .any(|candidate| candidate.view.title.contains("mbid-123"))
    );

    let boom = album("Radiohead", "Boom");
    let failed_feed = indexers.search(&IndexerQuery::Album(&boom), USER).await;
    assert!(failed_feed.hits.is_empty() && !failed_feed.complete);

    // A failing plugin source answers Rejected(SourceUnanswered) on search and
    // enqueue; a clean empty stays Ok([]) / NoSource.
    let fault_journal = journal_with_task("t-fault-boom", "Radiohead", "Boom").await;
    fault_journal
        .run("test.seed_empty", |store| {
            store.insert_task(
                &NewTask {
                    id: "t-fault-empty".into(),
                    user_id: "u1".into(),
                    artist_name: "Radiohead".into(),
                    album_title: "Empty".into(),
                    release_group_mbid: "rg-empty".into(),
                    origin: "user".into(),
                    retry_count: 0,
                },
                1_700_000_000.0,
            )
        })
        .await
        .expect("empty task seeds");
    let fault_source = plugin_client(&rig, "fault-client", fault_journal).await;
    assert_eq!(
        rejected_reason(fault_source.search(&boom).await),
        Reason::SourceUnanswered
    );
    assert_eq!(
        rejected_reason(fault_source.enqueue("t-fault-boom", 0).await),
        Reason::SourceUnanswered
    );
    assert!(
        fault_source
            .search(&album("Radiohead", "Empty"))
            .await
            .is_ok_and(|h| h.is_empty())
    );
    assert_eq!(
        rejected_reason(fault_source.enqueue("t-fault-empty", 0).await),
        Reason::NoSource
    );

    // A plugin client's own word on whose fault a failure was.
    let worker_db = AcquireDb::scratch().expect("scratch db");
    worker_db
        .add_user("u1", "U", "user")
        .await
        .expect("user seeds");
    let worker_dir = worker_db
        .path()
        .parent()
        .expect("scratch dir")
        .to_path_buf();
    let journal = Arc::new(Journal::new(worker_db.clone(), quiet_ticks()));
    for fault in ["local", "source", "unknown"] {
        let task = NewTask {
            id: format!("t-{fault}"),
            user_id: "u1".to_owned(),
            artist_name: "Test Artist".to_owned(),
            album_title: "Fixtures".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let mut handle = SourceHandle::new(SourceTag::plugin("fault-client"));
        handle.plugin_token = fault.to_owned();
        handle.release_identity = format!("release-{fault}");
        let handle = serde_json::to_string(&handle).expect("handle encodes");
        journal
            .run("test.seed", move |store| {
                store.insert_task(&task, 1_700_000_000.0)?;
                store.transition_task(&task.id, TaskStatus::Downloading, 1_700_000_000.0, None)?;
                store.insert_attempt(
                    &format!("{}-a0", task.id),
                    &task.id,
                    "plugin:fault-client",
                    0,
                    "",
                    &handle,
                    AttemptState::InUse,
                    1_700_000_000.0,
                )
            })
            .await
            .expect("download seeds");
    }
    let settings =
        droppedneedle_acquire::test_support::scratch_settings(&worker_dir.join("settings"))
            .expect("settings open");
    let (worker, _) = crate::common::acquire::worker_over(
        &worker_db,
        journal.clone(),
        &settings,
        worker_dir.join("slskd"),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        Some(rig.host.clone()),
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    // One poll round fails each over.
    worker.poll_once().await;

    let mut blocked: Vec<String> = journal
        .read_quarantine_set(
            journal.db().now_unix_f64(),
            droppedneedle_acquire::downloads::QUARANTINE_TTL_SECONDS,
        )
        .await
        .expect("blocklist reads")
        .into_iter()
        .map(|(_, identity)| identity)
        .collect();
    blocked.sort();
    assert_eq!(blocked, ["release-source", "release-unknown"]);
    let local = journal
        .read_task("t-local")
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(
        (local.status, local.outcome_code),
        (TaskStatus::Queued, Some(Reason::LocalFault)),
        "a local failure moves on, saying why"
    );
}

const NZB: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file subject="dummy"></file></nzb>"#;

/// What the feeds answer `t=caps` with: no daily limits, so caps never
/// concern the searches these tests make.
const FEED_CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps><server appversion="1.0" version="0.1" title="Test" strapline="Test"/>
<limits max="100" default="100"/>
<searching><search available="yes" supportedParams="q"/><audio-search available="no" supportedParams=""/></searching>
<categories><category id="3000" name="Audio"><subcat id="3040" name="Lossless"/></category></categories></caps>"#;

/// Policy for the pacing tests: short timeouts, the default band.
fn test_policy() -> UsenetPolicy {
    UsenetPolicy {
        indexer_timeout: Duration::from_secs(10),
        enqueue_timeout: Duration::from_secs(10),
        poll_timeout: Duration::from_secs(10),
        ..UsenetPolicy::v2_defaults()
    }
}

/// The 300 MB release the feeds below list.
const FEED_SIZE: u64 = 314_572_800;

/// How a feed's one release link answers a grab.
#[derive(Clone, Copy)]
enum GrabAnswer {
    /// A real NZB.
    Nzb,
    /// A 429 with this `Retry-After`, then a real NZB.
    FirstPaced(u64),
    /// This status and body, whatever the grab.
    Fixed(StatusCode, &'static str),
}

/// A Newznab feed at `/api` listing one release, its grab link counting
/// calls, and the `<newznab:apilimits>` line it advertises when given.
struct Feed {
    base: String,
    grabs: Arc<AtomicUsize>,
    _server: droppedneedle_testkit::usenet::ServerGuard,
}

async fn one_release_feed(title: &str, limits: &str, grab: GrabAnswer) -> Feed {
    let grabs = Arc::new(AtomicUsize::new(0));
    let body = Arc::new(std::sync::Mutex::new(String::new()));
    let listed = Arc::clone(&body);
    let router = Router::new()
        .route(
            "/api",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let caps = params.get("t").is_some_and(|kind| kind == "caps");
                    let body = if caps {
                        FEED_CAPS.to_owned()
                    } else {
                        listed.lock().map(|body| body.clone()).unwrap_or_default()
                    };
                    async move {
                        let content_type = if caps {
                            "application/xml"
                        } else {
                            "application/rss+xml"
                        };
                        ([(header::CONTENT_TYPE, content_type)], body)
                    }
                },
            ),
        )
        .route(
            "/getnzb/release.nzb",
            get({
                let grabs = Arc::clone(&grabs);
                move || {
                    let call = grabs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move {
                        match grab {
                            GrabAnswer::Nzb => (
                                [(header::CONTENT_TYPE, "application/x-nzb")],
                                NZB.to_owned(),
                            )
                                .into_response(),
                            GrabAnswer::FirstPaced(secs) if call == 0 => (
                                StatusCode::TOO_MANY_REQUESTS,
                                [(header::RETRY_AFTER, secs.to_string())],
                            )
                                .into_response(),
                            GrabAnswer::FirstPaced(_) => (
                                [(header::CONTENT_TYPE, "application/x-nzb")],
                                NZB.to_owned(),
                            )
                                .into_response(),
                            GrabAnswer::Fixed(status, body) => {
                                (status, [(header::CONTENT_TYPE, "application/xml")], body)
                                    .into_response()
                            }
                        }
                    }
                }
            }),
        );
    let (base, server) = serve_loopback(router).await.expect("feed serves");
    if let Ok(mut body) = body.lock() {
        *body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>{limits}
  <item>
   <title>{title}</title>
   <guid>{title}</guid>
   <enclosure url="{base}/getnzb/release.nzb" length="{FEED_SIZE}" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="{FEED_SIZE}"/>
   <newznab:attr name="files" value="12"/>
  </item>
 </channel>
</rss>"#
        );
    }
    Feed {
        base,
        grabs,
        _server: server,
    }
}

/// The indexers' Newznab clients over a clock the test drives, so a cap's
/// wait is measured from the test's time.
fn newznab_on_clock(clock: &Arc<ManualClock>) -> NewznabIndexers {
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    Providers::unpaced_on(
        Arc::new(droppedneedle_providers::ReqwestWire::new(&http)),
        Arc::clone(clock) as Arc<dyn droppedneedle_kernel::clock::Clock>,
        ProviderEndpoints::closed(),
    )
    .newznab
}

/// A Usenet source over `clients` and one Newznab entry per tuple, in
/// priority order.
async fn source_over(
    journal: &Arc<Journal>,
    clients: UsenetClients,
    entries: Vec<(&str, NewznabClient, u32)>,
) -> UsenetSource {
    let indexers: Vec<Arc<dyn Indexer>> = entries
        .into_iter()
        .map(|(id, client, priority)| {
            Arc::new(NewznabIndexer::new(
                vec![NewznabIndexerEntry {
                    client,
                    id: id.to_owned(),
                    name: id.to_owned(),
                    categories: vec![3040],
                    enabled: true,
                    priority,
                    limit: 100,
                }],
                WAIT,
                WAIT,
            )) as Arc<dyn Indexer>
        })
        .collect();
    UsenetSource::new(
        clients,
        indexers,
        test_policy(),
        Arc::clone(journal),
        None,
        no_targets(journal).await,
    )
}

/// A SABnzbd queue at its mock, with its downloads mount under `dir`.
fn sab_queue(base: &str, dir: &Path) -> UsenetQueue {
    UsenetQueue::Sabnzbd(Arc::new(SabnzbdQueue::new(
        SabnzbdClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            base,
            "SABKEY",
            2,
            Duration::from_millis(1),
        ),
        base,
        "SABKEY",
        dir.join("complete"),
        test_policy(),
    )))
}

/// A paced grab through the source seam keeps the wait the indexer named,
/// for SABnzbd and NZBGet alike, and never looks like a rejected release.
#[tokio::test]
async fn nzb_paced_retry_after_survives_the_source_seam() {
    use droppedneedle_acquire::downloads::sources::SourceError;

    const NOW: i64 = 1_700_000_000;
    let clock = Arc::new(ManualClock::at(NOW * 1000));
    let oldest = time::OffsetDateTime::from_unix_timestamp(NOW - 86_400 + 120)
        .expect("stamp")
        .format(&time::format_description::well_known::Rfc2822)
        .expect("rfc2822");
    let limits = format!(
        r#"<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="1" grabMax="1" grabOldestTime="{oldest}"/>"#
    );
    let feed = one_release_feed("Portishead - Dummy (1994) [FLAC]", &limits, GrabAnswer::Nzb).await;
    let newznab = newznab_on_clock(&clock);
    let client = newznab.client("paced", "Paced", &format!("{}/api", feed.base), "NZKEY");
    let dir = ScratchDir::new("paced-seam");

    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    let journal = journal_with_task("t-sab-paced", "Portishead", "Dummy").await;
    let source = source_over(
        &journal,
        sab_queue(&sab_base, &dir).into(),
        vec![("paced", client.clone(), 1)],
    )
    .await;
    let error = source
        .enqueue("t-sab-paced", 0)
        .await
        .expect_err("the grab is paced");
    assert!(
        matches!(
            error,
            SourceError::Paced {
                retry_after: Some(120),
                ..
            }
        ),
        "SABnzbd: {error:?}"
    );
    assert_eq!(
        feed.grabs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a capped grab is never sent"
    );
    // A manual search / review at a grab cap answers Rejected(SourceUnanswered).
    assert_eq!(
        rejected_reason(source.search(&album("Portishead", "Dummy")).await),
        Reason::SourceUnanswered
    );

    let nzbget = NzbgetMock::new();
    let (nzbget_base, _nzbget_server) = serve_loopback(nzbget.router())
        .await
        .expect("nzbget serves");
    let queue = NzbgetQueue::new(
        NzbgetClient::new(
            droppedneedle_kernel::http_client::HttpClientFactory::new()
                .expect("http")
                .same_host_redirects()
                .clone(),
            grab_http(),
            public_grab_http(),
            &nzbget_base,
            "",
            "",
            2,
            Duration::from_millis(1),
        ),
        &nzbget_base,
        dir.join("nzbget"),
        test_policy(),
    );
    let journal = journal_with_task("t-nzb-paced", "Portishead", "Dummy").await;
    let source = source_over(
        &journal,
        UsenetQueue::Nzbget(Arc::new(queue)).into(),
        vec![("paced", client, 1)],
    )
    .await;
    let error = source
        .enqueue("t-nzb-paced", 0)
        .await
        .expect_err("the grab is paced");
    assert!(
        matches!(
            error,
            SourceError::Paced {
                retry_after: Some(120),
                ..
            }
        ),
        "NZBGet: {error:?}"
    );
}

/// A capped indexer's warm search cache is not served, and the pick falls
/// through to the next indexer's release instead of retrying the capped one.
#[tokio::test]
async fn capped_indexer_is_skipped_in_cache_and_enqueue_pick() {
    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let newznab = newznab_on_clock(&clock);
    let primed = "Portishead - Dummy (1994) [FLAC]";
    let other = "Portishead - Dummy (1994) [FLAC] [Remaster]";
    let capped = one_release_feed(
        primed,
        r#"<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="1" grabMax="1"/>"#,
        GrabAnswer::Nzb,
    )
    .await;
    let fresh = one_release_feed(other, "", GrabAnswer::Nzb).await;
    let dir = ScratchDir::new("capped-indexer");
    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    let journal = journal_with_task("t-skip", "Portishead", "Dummy").await;
    let source = source_over(
        &journal,
        sab_queue(&sab_base, &dir).into(),
        vec![
            (
                "capped",
                newznab.client("capped", "Capped", &format!("{}/api", capped.base), "NZKEY"),
                1,
            ),
            (
                "fresh",
                newznab.client("fresh", "Fresh", &format!("{}/api", fresh.base), "NZKEY"),
                2,
            ),
        ],
    )
    .await;

    // The first look warms both caches; the cap is read from this answer.
    let first = source
        .search(&album("Portishead", "Dummy"))
        .await
        .expect("searches");
    let titles: Vec<&str> = first
        .iter()
        .map(|candidate| candidate.view.title.as_str())
        .collect();
    assert!(titles.contains(&primed), "{titles:?}");
    assert!(titles.contains(&other), "{titles:?}");

    // The capped indexer's cached copy is not served again.
    let second = source
        .search(&album("Portishead", "Dummy"))
        .await
        .expect("searches");
    let titles: Vec<&str> = second
        .iter()
        .map(|candidate| candidate.view.title.as_str())
        .collect();
    assert!(!titles.contains(&primed), "capped cache served: {titles:?}");
    assert!(titles.contains(&other), "{titles:?}");

    let handle = source.enqueue("t-skip", 0).await.expect("takes the other");
    assert_eq!(
        handle.release_identity,
        usenet_identity(other, FEED_SIZE),
        "the pick moves to the indexer that can still grab"
    );
    assert_eq!(
        capped.grabs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the capped indexer is never asked"
    );
    assert_eq!(
        fresh.grabs.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the other indexer's grab is sent"
    );
}

/// A grab the indexer answers with a 429 moves the pick to the next
/// indexer rather than failing the task; when every indexer is capped the
/// task waits instead of being rejected as having no source.
#[tokio::test]
async fn paced_grabs_fall_over_and_pace_the_task_when_every_indexer_is_capped() {
    use droppedneedle_acquire::downloads::sources::SourceError;

    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let newznab = newznab_on_clock(&clock);
    let first_choice = "Portishead - Dummy (1994) [FLAC]";
    let other = "Portishead - Dummy (1994) [FLAC] [Remaster]";
    let paced = one_release_feed(first_choice, "", GrabAnswer::FirstPaced(120)).await;
    let fresh = one_release_feed(other, "", GrabAnswer::Nzb).await;
    let dir = ScratchDir::new("paced-grab");
    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    let journal = journal_with_task("t-fallover", "Portishead", "Dummy").await;
    let source = source_over(
        &journal,
        sab_queue(&sab_base, &dir).into(),
        vec![
            (
                "paced",
                newznab.client("paced", "Paced", &format!("{}/api", paced.base), "NZKEY"),
                1,
            ),
            (
                "fresh",
                newznab.client("fresh", "Fresh", &format!("{}/api", fresh.base), "NZKEY"),
                2,
            ),
        ],
    )
    .await;
    let handle = source
        .enqueue("t-fallover", 0)
        .await
        .expect("the next indexer takes it");
    assert_eq!(
        handle.release_identity,
        usenet_identity(other, FEED_SIZE),
        "the paced release is skipped"
    );
    assert_eq!(
        paced.grabs.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the paced grab was asked once"
    );
    assert_eq!(
        fresh.grabs.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the other indexer's grab is sent"
    );

    // Every indexer capped: the task waits for the shortest cap.
    let capped_a = one_release_feed(
        first_choice,
        r#"<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="1" grabMax="1"/>"#,
        GrabAnswer::Nzb,
    )
    .await;
    let capped_b = one_release_feed(
        other,
        r#"<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="1" grabMax="1"/>"#,
        GrabAnswer::Nzb,
    )
    .await;
    let journal = journal_with_task("t-both-capped", "Portishead", "Dummy").await;
    let source = source_over(
        &journal,
        UsenetQueue::Sabnzbd(Arc::new(SabnzbdQueue::new(
            SabnzbdClient::new(
                reqwest::Client::new(),
                grab_http(),
                public_grab_http(),
                &sab_base,
                "SABKEY",
                2,
                Duration::from_millis(1),
            ),
            &sab_base,
            "SABKEY",
            dir.join("complete"),
            test_policy(),
        )))
        .into(),
        vec![
            (
                "capped-a",
                newznab.client(
                    "capped-a",
                    "Capped A",
                    &format!("{}/api", capped_a.base),
                    "NZKEY",
                ),
                1,
            ),
            (
                "capped-b",
                newznab.client(
                    "capped-b",
                    "Capped B",
                    &format!("{}/api", capped_b.base),
                    "NZKEY",
                ),
                2,
            ),
        ],
    )
    .await;
    let error = source
        .enqueue("t-both-capped", 0)
        .await
        .expect_err("both indexers are capped");
    assert!(
        matches!(
            error,
            SourceError::Paced {
                retry_after: Some(_),
                ..
            }
        ),
        "a capped pick is paced, never rejected: {error:?}"
    );
    assert_eq!(
        capped_a.grabs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no capped grab is sent"
    );
    assert_eq!(
        capped_b.grabs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no capped grab is sent"
    );
}

/// What an indexer answers for a release it no longer has.
const GONE_300: &str =
    r#"<?xml version="1.0" encoding="UTF-8"?><error code="300" description="No such item"/>"#;

/// Indexer error that is not "no such item".
const LIMIT_500: &str =
    r#"<?xml version="1.0"?><error code="500" description="Request limit reached"/>"#;

const FIRST_CHOICE: &str = "Portishead - Dummy (1994) [FLAC]";
const SECOND_CHOICE: &str = "Portishead - Dummy (1994) [FLAC] [Remaster]";

/// The Usenet client a walk hands its NZB to.
enum Client {
    Sabnzbd(SabnzbdMock),
    Nzbget(NzbgetMock),
}

impl Client {
    /// NZBs handed to the client so far.
    fn handed_over(&self) -> usize {
        match self {
            Client::Sabnzbd(mock) => mock.state().add_file_requests.len(),
            Client::Nzbget(mock) => mock.calls_to("append").len(),
        }
    }
}

/// Wraps an indexer and counts every `Indexer::search` call, independent of
/// the inner indexer's search cache.
struct CountedIndexer {
    inner: NewznabIndexer,
    searches: Arc<AtomicUsize>,
}

impl Indexer for CountedIndexer {
    fn search<'a>(
        &'a self,
        query: &'a IndexerQuery<'a>,
        priority: RequestPriority,
    ) -> futures_util::future::BoxFuture<'a, droppedneedle_acquire::usenet::indexer::IndexerSearch>
    {
        self.searches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.search(query, priority)
    }

    fn grab_client(&self, indexer_id: &str) -> Option<NewznabClient> {
        self.inner.grab_client(indexer_id)
    }

    fn grab_wait(&self) -> Option<Duration> {
        self.inner.grab_wait()
    }
}

fn counted_indexer(
    id: &str,
    client: NewznabClient,
    priority: u32,
) -> (Arc<dyn Indexer>, Arc<AtomicUsize>) {
    let searches = Arc::new(AtomicUsize::new(0));
    let indexer = Arc::new(CountedIndexer {
        inner: NewznabIndexer::new(
            vec![NewznabIndexerEntry {
                client,
                id: id.to_owned(),
                name: id.to_owned(),
                categories: vec![3040],
                enabled: true,
                priority,
                limit: 100,
            }],
            WAIT,
            WAIT,
        ),
        searches: Arc::clone(&searches),
    }) as Arc<dyn Indexer>;
    (indexer, searches)
}

/// A source over two indexers, each listing one release: the first choice
/// answers its grab as `first` says, the second choice as `second` says.
struct Pair {
    source: UsenetSource,
    journal: Arc<Journal>,
    first: Feed,
    second: Feed,
    first_searches: Arc<AtomicUsize>,
    second_searches: Arc<AtomicUsize>,
    client: Client,
    _servers: Vec<droppedneedle_testkit::usenet::ServerGuard>,
    _dir: ScratchDir,
}

async fn pair(task_id: &str, first: GrabAnswer, second: GrabAnswer, nzbget: bool) -> Pair {
    pair_with(task_id, first, second, "", nzbget).await
}

/// [`pair`] with the `<newznab:apilimits>` line the second indexer advertises.
async fn pair_with(
    task_id: &str,
    first: GrabAnswer,
    second: GrabAnswer,
    second_limits: &str,
    nzbget: bool,
) -> Pair {
    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let newznab = newznab_on_clock(&clock);
    let first = one_release_feed(FIRST_CHOICE, "", first).await;
    let second = one_release_feed(SECOND_CHOICE, second_limits, second).await;
    let dir = ScratchDir::new("gone-pair");
    let (client, queue, server) = if nzbget {
        let mock = NzbgetMock::new();
        let (base, server) = serve_loopback(mock.router()).await.expect("nzbget serves");
        let queue = nzbget_queue(&base, dir.join("nzbget"));
        (Client::Nzbget(mock), queue, server)
    } else {
        let mock = SabnzbdMock::new();
        let (base, server) = serve_loopback(mock.router()).await.expect("sab serves");
        let queue = sab_queue(&base, &dir);
        (Client::Sabnzbd(mock), queue, server)
    };
    let journal = journal_with_task(task_id, "Portishead", "Dummy").await;
    let (first_idx, first_searches) = counted_indexer(
        "first",
        newznab.client("first", "First", &format!("{}/api", first.base), "NZKEY"),
        1,
    );
    let (second_idx, second_searches) = counted_indexer(
        "second",
        newznab.client("second", "Second", &format!("{}/api", second.base), "NZKEY"),
        2,
    );
    let source = UsenetSource::new(
        queue.into(),
        vec![first_idx, second_idx],
        test_policy(),
        Arc::clone(&journal),
        None,
        no_targets(&journal).await,
    );
    Pair {
        source,
        journal,
        first,
        second,
        first_searches,
        second_searches,
        client,
        _servers: vec![server],
        _dir: dir,
    }
}

impl Pair {
    /// How many times each indexer's `search` method was called.
    fn searches(&self) -> (usize, usize) {
        (
            self.first_searches
                .load(std::sync::atomic::Ordering::SeqCst),
            self.second_searches
                .load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    /// Zero the search counters before measuring one enqueue call.
    fn reset_searches(&self) {
        self.first_searches
            .store(0, std::sync::atomic::Ordering::SeqCst);
        self.second_searches
            .store(0, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many times each indexer was asked for its NZB.
    fn grabs(&self) -> (usize, usize) {
        let count = |feed: &Feed| feed.grabs.load(std::sync::atomic::Ordering::SeqCst);
        (count(&self.first), count(&self.second))
    }

    /// The blocklist rows, as the Settings page lists them.
    async fn blocked(&self) -> Vec<droppedneedle_acquire::downloads::store::QuarantineRow> {
        self.journal
            .read_quarantine_page(None, 50)
            .await
            .expect("quarantine reads")
            .0
    }
}

/// A release its indexer no longer has (code 300 under any 2xx or 4xx
/// that is not a refused key or a limit, or a plain 404 or 410) is
/// blocklisted as a failed download of the task's album, for 7 days, and
/// the walk takes the next release, through SABnzbd and NZBGet alike.
#[tokio::test]
async fn a_release_gone_at_its_indexer_is_blocklisted_and_the_next_one_taken() {
    use droppedneedle_acquire::downloads::quarantine::QuarantineReason;

    let cases = [
        ("300 under 200", StatusCode::OK, GONE_300, false),
        ("NZBGet, 410", StatusCode::GONE, "", true),
    ];
    for (name, status, body, nzbget) in cases {
        let rig = pair(
            "t-gone",
            GrabAnswer::Fixed(status, body),
            GrabAnswer::Nzb,
            nzbget,
        )
        .await;
        let handle = rig.source.enqueue("t-gone", 0).await.expect(name);
        assert_eq!(
            handle.release_identity,
            usenet_identity(SECOND_CHOICE, FEED_SIZE),
            "{name}: the second release is handed over"
        );
        assert!(!handle.pinned, "{name}");
        assert_eq!(rig.searches(), (1, 1), "{name}: one search per indexer");
        assert_eq!(rig.grabs(), (1, 1), "{name}");
        assert_eq!(
            rig.client.handed_over(),
            1,
            "{name}: one NZB reaches the client"
        );
        let rows = rig.blocked().await;
        assert_eq!(rows.len(), 1, "{name}: {rows:?}");
        let row = &rows[0];
        assert_eq!(row.source, "usenet", "{name}");
        assert_eq!(
            row.identity,
            usenet_identity(FIRST_CHOICE, FEED_SIZE),
            "{name}"
        );
        assert_eq!(row.release_group_mbid.as_deref(), Some("rg-1"), "{name}");
        assert_eq!(
            row.reason,
            QuarantineReason::DownloadFailed.as_str(),
            "{name}"
        );
        assert_eq!(row.reason_code, Some(Reason::DownloadFailed), "{name}");
        // A retry of the album lifts the block, as for any failed download.
        let cleared = rig
            .journal
            .run("test.retry", |store| {
                store.delete_quarantine_for_album("rg-1")
            })
            .await
            .expect("retry clears");
        assert_eq!(cleared, 1, "{name}");
    }
}

/// Every release gone: the task is rejected as a failed download, so the
/// worker moves to the next source or settles it, never a 15-minute wait.
/// A paced or capped indexer keeps the wait, and non-gone errors block
/// nothing.
#[tokio::test]
async fn gone_releases_reject_the_task_unless_an_indexer_paced() {
    let gone = GrabAnswer::Fixed(StatusCode::OK, GONE_300);
    let rig = pair("t-all-gone", gone, gone, false).await;
    let error = rig
        .source
        .enqueue("t-all-gone", 0)
        .await
        .expect_err("nothing is left");
    assert!(
        matches!(
            error,
            SourceError::Rejected {
                reason: Reason::DownloadFailed,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(rig.searches(), (1, 1), "one search per indexer");
    assert_eq!(rig.grabs(), (1, 1));
    assert_eq!(rig.client.handed_over(), 0);
    assert_eq!(rig.blocked().await.len(), 2, "both are blocklisted");

    let rig = pair(
        "t-gone-paced",
        gone,
        GrabAnswer::Fixed(StatusCode::TOO_MANY_REQUESTS, ""),
        false,
    )
    .await;
    let error = rig
        .source
        .enqueue("t-gone-paced", 0)
        .await
        .expect_err("one is gone, one is paced");
    assert!(matches!(error, SourceError::Paced { .. }), "{error:?}");
    assert_eq!(rig.searches(), (1, 1), "one search per indexer");
    assert_eq!(
        rig.blocked().await.len(),
        1,
        "only the gone release is blocklisted"
    );

    // One indexer is at its grab cap before the search (and so lists
    // nothing): the task waits for the cap, and the cap is not asked.
    let capped = r#"<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="1" grabMax="1"/>"#;
    let rig = pair_with(
        "t-cap",
        GrabAnswer::Fixed(StatusCode::NOT_FOUND, ""),
        GrabAnswer::Nzb,
        capped,
        false,
    )
    .await;
    let _ = rig.source.search(&album("Portishead", "Dummy")).await;
    rig.reset_searches();
    let error = rig
        .source
        .enqueue("t-cap", 0)
        .await
        .expect_err("the cap has to be waited out");
    assert!(
        matches!(
            error,
            SourceError::Paced {
                retry_after: Some(_),
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(rig.searches(), (1, 1), "one search per indexer");
    assert_eq!(rig.grabs(), (1, 0), "the capped indexer is not asked");
    assert_eq!(rig.blocked().await.len(), 1, "the gone release is blocked");

    // Representative non-gone failures blocklist nothing, even with 404 or
    // code 300.
    for (name, status, body) in [
        ("404 limit 500", StatusCode::NOT_FOUND, LIMIT_500),
        ("401 gone 300", StatusCode::UNAUTHORIZED, GONE_300),
    ] {
        let rig = pair(
            "t-other",
            GrabAnswer::Fixed(status, body),
            GrabAnswer::Fixed(status, body),
            false,
        )
        .await;
        let error = rig
            .source
            .enqueue("t-other", 0)
            .await
            .expect_err("the grab fails");
        assert!(
            matches!(error, SourceError::Unavailable(_)),
            "{name}: {error:?}"
        );
        assert_eq!(rig.searches(), (1, 1), "{name}: one search per indexer");
        assert!(rig.blocked().await.is_empty(), "{name}");
    }
}

/// Link the pick of the release titled `title` to `task`, as the search
/// review (or a person) makes it from the source's own listing.
async fn pick_listed(
    source: &UsenetSource,
    journal: &Arc<Journal>,
    task: &str,
    title: &str,
    by_person: bool,
) {
    use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};

    let listed = source
        .search(&album("Portishead", "Dummy"))
        .await
        .expect("searches");
    let index = listed
        .iter()
        .position(|candidate| candidate.view.title == title)
        .expect("the release is listed");
    let jobs = JobStore::new(journal.db().clone());
    jobs.insert(NewJob {
        id: "job-1".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        year: None,
        release_group_mbid: Some("rg-1".to_owned()),
        release_mbid: None,
    })
    .await
    .expect("job inserts");
    let payload = JobPayload {
        candidates: listed,
        ..JobPayload::default()
    };
    assert!(
        jobs.finish("job-1", JobStatus::Completed, payload, None)
            .await
            .expect("job finishes")
    );
    let id = task.to_owned();
    journal
        .run("test.pick", move |store| {
            store.link_candidate(
                &id,
                "usenet",
                None,
                "job-1",
                i64::try_from(index).expect("index"),
                by_person,
                1_700_000_001.0,
            )
        })
        .await
        .expect("pick links");
}

/// A pick the automatic review made, gone at its indexer, is blocklisted
/// and the walk takes another release, unpinned, reusing the same album
/// search. One a person picked is blocklisted and rejected: no other
/// Usenet release in its place. If the review's pick was the only release,
/// the task fails as a failed download.
#[tokio::test]
async fn a_picked_release_gone_at_its_indexer_falls_through_only_for_the_review() {
    for by_person in [false, true] {
        let task = if by_person { "t-person" } else { "t-review" };
        let gone = GrabAnswer::Fixed(StatusCode::GONE, "");
        let rig = pair(task, gone, GrabAnswer::Nzb, false).await;
        pick_listed(&rig.source, &rig.journal, task, FIRST_CHOICE, by_person).await;
        rig.reset_searches();

        let result = rig.source.enqueue(task, 0).await;
        assert_eq!(
            rig.searches(),
            (1, 1),
            "person={by_person}: one search per indexer"
        );
        assert_eq!(rig.blocked().await.len(), 1, "person={by_person}");
        if by_person {
            let error = result.expect_err("a person's pick is not swapped");
            assert!(
                matches!(
                    error,
                    SourceError::Rejected {
                        reason: Reason::DownloadFailed,
                        ..
                    }
                ),
                "{error:?}"
            );
            assert_eq!(rig.grabs(), (1, 0), "no other release is fetched");
            assert_eq!(rig.client.handed_over(), 0);
        } else {
            let handle = result.expect("the review's pick falls through");
            assert_eq!(
                handle.release_identity,
                usenet_identity(SECOND_CHOICE, FEED_SIZE)
            );
            assert!(!handle.pinned, "the new release is no pick");
            assert_eq!(rig.grabs(), (1, 1), "the gone release is asked once");
            assert_eq!(rig.client.handed_over(), 1);
        }
    }

    // The review's pick was the only release and it is gone: the task is
    // rejected as a failed download, not as having no source.
    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let newznab = newznab_on_clock(&clock);
    let feed = one_release_feed(FIRST_CHOICE, "", GrabAnswer::Fixed(StatusCode::GONE, "")).await;
    let dir = ScratchDir::new("gone-solo");
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("sab serves");
    let journal = journal_with_task("t-solo", "Portishead", "Dummy").await;
    let (only_idx, only_searches) = counted_indexer(
        "only",
        newznab.client("only", "Only", &format!("{}/api", feed.base), "NZKEY"),
        1,
    );
    let source = UsenetSource::new(
        sab_queue(&base, &dir).into(),
        vec![only_idx],
        test_policy(),
        Arc::clone(&journal),
        None,
        no_targets(&journal).await,
    );
    pick_listed(&source, &journal, "t-solo", FIRST_CHOICE, false).await;
    only_searches.store(0, std::sync::atomic::Ordering::SeqCst);

    let error = source
        .enqueue("t-solo", 0)
        .await
        .expect_err("nothing is left");
    assert!(
        matches!(
            error,
            SourceError::Rejected {
                reason: Reason::DownloadFailed,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(only_searches.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(feed.grabs.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(mock.state().add_file_requests.is_empty());
}

/// A track task: the album's release is gone, the one for the title alone
/// is there. The same call takes it, as a failover would, instead of
/// settling the task as failed.
#[tokio::test]
async fn a_gone_album_release_leaves_the_title_release_to_the_same_call() {
    use crate::common::acquire::FixedAlbums;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack, ReleaseCandidate};
    use droppedneedle_acquire::usenet::indexer::IndexerSearch;
    use droppedneedle_acquire::usenet::newznab::{IndexerResult, UsenetRelease};

    /// An indexer listing one set of releases for an album query and
    /// another for a title query, counting calls of each.
    struct Split {
        albums: Vec<IndexerResult>,
        tracks: Vec<IndexerResult>,
        album_searches: Arc<AtomicUsize>,
        track_searches: Arc<AtomicUsize>,
    }
    impl Indexer for Split {
        fn search<'a>(
            &'a self,
            query: &'a IndexerQuery<'a>,
            _: RequestPriority,
        ) -> futures_util::future::BoxFuture<'a, IndexerSearch> {
            let hits = match query {
                IndexerQuery::Album(_) => {
                    self.album_searches
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    self.albums.clone()
                }
                IndexerQuery::Track { .. } => {
                    self.track_searches
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    self.tracks.clone()
                }
            };
            Box::pin(async move {
                IndexerSearch {
                    hits,
                    complete: true,
                }
            })
        }
    }
    let hit = |title: &str, url: String, size: u64| IndexerResult {
        source: SourceTag::Usenet,
        usenet: UsenetRelease {
            indexer_id: "fake".into(),
            indexer_name: "Fake".into(),
            guid: title.into(),
            title: title.into(),
            nzb_url: url,
            size_bytes: size,
            category_ids: vec![3040],
            grabs: None,
            files: None,
            usenet_date: None,
            password: 0,
        },
    };
    const REC: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const REL: &str = "cccccccc-0000-4000-8000-000000000001";
    const RG: &str = "dddddddd-0000-4000-8000-000000000001";
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("sab serves");
    let dir = ScratchDir::new("gone-title");
    let journal = journal_with_task("t-other", "Portishead", "Dummy").await;
    journal
        .run("test.track", |store| {
            store.insert_track_task(
                &NewTask {
                    id: "t-track".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_title: "Roads".to_owned(),
                    release_group_mbid: String::new(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                REC,
                1_700_000_000.0,
            )
        })
        .await
        .expect("track task seeds");
    let mut albums = FixedAlbums::default();
    albums.recordings.insert(
        REC.to_owned(),
        vec![ReleaseCandidate {
            id: REL.to_owned(),
            status: Some("Official".to_owned()),
            date: Some("1994-08-22".to_owned()),
            release_group_mbid: RG.to_owned(),
            primary_type: Some("Album".to_owned()),
            secondary_types: Vec::new(),
        }],
    );
    albums.releases.insert(
        REL.to_owned(),
        AlbumRelease {
            id: REL.to_owned(),
            title: "Dummy".to_owned(),
            release_group_mbid: RG.to_owned(),
            artist: "Portishead".to_owned(),
            various_artists: false,
            year: Some(1994),
            barcode: None,
            tracks: (1..=10)
                .map(|n| AlbumTrack {
                    disc: 1,
                    position: n,
                    title: if n == 1 {
                        "Roads".to_owned()
                    } else {
                        format!("T{n}")
                    },
                    duration_seconds: Some(300.0),
                    recording_mbid: format!("aaaaaaaa-0000-4000-8000-{n:012}"),
                    release_track_mbid: format!("bbbbbbbb-0000-4000-8000-{n:012}"),
                    isrcs: Vec::new(),
                })
                .collect(),
        },
    );
    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(albums),
        crate::common::bundles::closed_catalog(journal.db().db()).await,
    ));
    let album_searches = Arc::new(AtomicUsize::new(0));
    let track_searches = Arc::new(AtomicUsize::new(0));
    let source = UsenetSource::new(
        sab_queue(&base, &dir).into(),
        vec![Arc::new(Split {
            albums: vec![hit(
                FIRST_CHOICE,
                format!("{base}/nzb/missing"),
                300_000_000,
            )],
            tracks: vec![hit(
                "Portishead - Roads [FLAC]",
                format!("{base}/nzb/good"),
                30_000_000,
            )],
            album_searches: Arc::clone(&album_searches),
            track_searches: Arc::clone(&track_searches),
        })],
        test_policy(),
        journal.clone(),
        None,
        targets,
    );

    let handle = source
        .enqueue("t-track", 0)
        .await
        .expect("the title's release is taken in the same call");
    assert_eq!(
        album_searches.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one album search"
    );
    assert_eq!(
        track_searches.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one track search"
    );
    assert_eq!(
        handle.release_identity,
        usenet_identity("Portishead - Roads [FLAC]", 30_000_000)
    );
    assert_eq!(mock.state().add_file_requests.len(), 1);
    let rows = journal
        .read_quarantine_page(None, 10)
        .await
        .expect("quarantine reads")
        .0;
    assert_eq!(rows.len(), 1, "only the album's release is blocked");
    assert_eq!(rows[0].identity, usenet_identity(FIRST_CHOICE, 300_000_000));
}

fn nzbget_queue(base: &str, mount: PathBuf) -> UsenetQueue {
    UsenetQueue::Nzbget(Arc::new(NzbgetQueue::new(
        NzbgetClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            base,
            "",
            "",
            2,
            Duration::from_millis(1),
        ),
        base,
        mount,
        test_policy(),
    )))
}

#[tokio::test]
async fn usenet_discard_removes_completed_job_folder_in_category_for_sabnzbd_and_nzbget() {
    let dir = ScratchDir::new("usenet-discard-ok");
    let journal = journal_with_task("t-discard", "Portishead", "Dummy").await;

    // SABnzbd: completed job inside a category subfolder with sidecars and nested folders.
    let sab_mock = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab_mock.router()).await.expect("sab serves");
    let sab_mount = dir.join("complete");
    let sab_cat = sab_mount.join("music");
    let sab_job_name = "droppedneedle-0123456789abcdef0123456789abcdef-0";
    let sab_job = sab_cat.join(sab_job_name);
    let sab_sibling = sab_cat.join("other-album");
    std::fs::create_dir_all(sab_job.join("disc1")).expect("sab job tree");
    std::fs::create_dir_all(&sab_sibling).expect("sab sibling");
    std::fs::write(sab_job.join("cover.jpg"), b"jpg").expect("cover");
    std::fs::write(sab_job.join("album.nfo"), b"nfo").expect("nfo");
    std::fs::write(sab_job.join("disc1/01.flac"), b"flac").expect("track");
    std::fs::write(sab_sibling.join("keep.flac"), b"keep").expect("sibling");
    sab_mock.history_job(
        "SABnzbd_nzo_done1",
        sab_job_name,
        "Completed",
        &format!("/data/Downloads/complete/music/{sab_job_name}"),
        1024,
        "",
    );
    let sab_source = UsenetSource::new(
        sab_queue(&sab_base, &dir).into(),
        Vec::new(),
        test_policy(),
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    let sab_handle = SourceHandle {
        job_name: sab_job_name.to_owned(),
        nzo_id: "SABnzbd_nzo_done1".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    assert!(
        sab_source
            .discard(&sab_handle)
            .await
            .expect("sabnzbd discard succeeds")
    );
    assert!(!sab_job.exists(), "SABnzbd job folder removed");
    assert!(sab_cat.is_dir(), "SABnzbd category folder stays");
    assert!(
        sab_sibling.join("keep.flac").is_file(),
        "SABnzbd sibling stays"
    );
    assert!(
        sab_mock.state().history_slots.is_empty(),
        "SABnzbd history cleared"
    );

    // NZBGet: completed job inside a category subfolder with sidecars and nested folders.
    let nzb_mock = NzbgetMock::new();
    let (nzb_base, _nzb_server) = serve_loopback(nzb_mock.router())
        .await
        .expect("nzbget serves");
    let nzb_mount = dir.join("nzbget");
    let nzb_cat = nzb_mount.join("music");
    let nzb_job_name = "droppedneedle-0123456789abcdef0123456789abcdef-1";
    let nzb_job = nzb_cat.join(nzb_job_name);
    let nzb_sibling = nzb_cat.join("other-album");
    std::fs::create_dir_all(nzb_job.join("sub")).expect("nzb job tree");
    std::fs::create_dir_all(&nzb_sibling).expect("nzb sibling");
    std::fs::write(nzb_job.join("cover.jpg"), b"jpg").expect("cover");
    std::fs::write(nzb_job.join("album.cue"), b"cue").expect("cue");
    std::fs::write(nzb_job.join("sub/01.flac"), b"flac").expect("track");
    std::fs::write(nzb_sibling.join("keep.flac"), b"keep").expect("sibling");
    nzb_mock.history_job(
        7,
        nzb_job_name,
        "SUCCESS/ALL",
        &format!("/downloads/completed/music/{nzb_job_name}"),
        1024,
    );
    let nzb_source = UsenetSource::new(
        nzbget_queue(&nzb_base, nzb_mount).into(),
        Vec::new(),
        test_policy(),
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    let nzb_handle = SourceHandle {
        job_name: nzb_job_name.to_owned(),
        nzo_id: "7".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    assert!(
        nzb_source
            .discard(&nzb_handle)
            .await
            .expect("nzbget discard succeeds")
    );
    assert!(!nzb_job.exists(), "NZBGet job folder removed");
    assert!(nzb_cat.is_dir(), "NZBGet category folder stays");
    assert!(
        nzb_sibling.join("keep.flac").is_file(),
        "NZBGet sibling stays"
    );
    assert!(
        nzb_mock.state().history.is_empty(),
        "NZBGet history cleared"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn usenet_discard_fails_closed_without_clearing_history_on_faults() {
    use droppedneedle_acquire::downloads::SourceError;
    use std::os::unix::fs::PermissionsExt as _;

    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    let dir = ScratchDir::new("usenet-discard-faults");
    let journal = journal_with_task("t-fault", "Portishead", "Dummy").await;
    let sab_mock = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab_mock.router()).await.expect("sab serves");
    let mount = dir.join("complete");
    let cat = mount.join("music");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&cat).expect("category");
    std::fs::create_dir_all(outside.join("secret")).expect("outside");
    std::fs::write(outside.join("secret/keep.txt"), b"secret").expect("secret");

    // 1. Symlink at the job folder: refused, outside untouched, history stays.
    let sym_job = "droppedneedle-sym-0";
    std::os::unix::fs::symlink(outside.join("secret"), cat.join(sym_job)).expect("symlink");
    sab_mock.history_job(
        "SABnzbd_nzo_sym",
        sym_job,
        "Completed",
        &format!("/data/Downloads/complete/music/{sym_job}"),
        128,
        "",
    );
    let source = UsenetSource::new(
        sab_queue(&sab_base, &dir).into(),
        Vec::new(),
        test_policy(),
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    let sym_handle = SourceHandle {
        job_name: sym_job.to_owned(),
        nzo_id: "SABnzbd_nzo_sym".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    let err = source
        .discard(&sym_handle)
        .await
        .expect_err("symlink job must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    assert!(
        outside.join("secret/keep.txt").is_file(),
        "symlink target untouched"
    );
    assert_eq!(
        sab_mock.state().history_slots.len(),
        1,
        "history kept after symlink fault"
    );

    // 2. Read-only job folder: removal fails with EACCES, history stays.
    let ro_job = "droppedneedle-ro-0";
    let ro_dir = cat.join(ro_job);
    std::fs::create_dir_all(&ro_dir).expect("ro dir");
    std::fs::write(ro_dir.join("cover.jpg"), b"jpg").expect("cover");
    let _guard = RestoreMode(ro_dir.clone());
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).expect("chmod 555");
    sab_mock.state().history_slots.clear();
    sab_mock.history_job(
        "SABnzbd_nzo_ro",
        ro_job,
        "Completed",
        &format!("/data/Downloads/complete/music/{ro_job}"),
        128,
        "",
    );
    let ro_handle = SourceHandle {
        job_name: ro_job.to_owned(),
        nzo_id: "SABnzbd_nzo_ro".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    let err = source
        .discard(&ro_handle)
        .await
        .expect_err("read-only folder must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    assert!(ro_dir.join("cover.jpg").is_file(), "read-only file stays");
    assert_eq!(
        sab_mock.state().history_slots.len(),
        1,
        "history kept after read-only fault"
    );
    drop(_guard);

    // 3. Offline / missing mount: refused without clearing history.
    let missing_dir = ScratchDir::new("usenet-discard-offline");
    let offline_source = UsenetSource::new(
        sab_queue(&sab_base, &missing_dir).into(),
        Vec::new(),
        test_policy(),
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    let err = offline_source
        .discard(&ro_handle)
        .await
        .expect_err("offline mount must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    assert_eq!(
        sab_mock.state().history_slots.len(),
        1,
        "history kept when mount is unhealthy"
    );
}

#[tokio::test]
async fn usenet_discard_handles_collision_suffix_refuses_foreign_and_client_gone() {
    let dir = ScratchDir::new("usenet-discard-names");
    let journal = journal_with_task("t-names", "Portishead", "Dummy").await;
    let sab_mock = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab_mock.router()).await.expect("sab serves");
    let cat = dir.join("complete/music");
    std::fs::create_dir_all(&cat).expect("category");

    // 1. SABnzbd collision-suffixed folder (`<job>.2`) is removed.
    let job_name = "droppedneedle-0123456789abcdef0123456789abcdef-0";
    let suffixed = cat.join(format!("{job_name}.2"));
    std::fs::create_dir_all(&suffixed).expect("suffixed folder");
    std::fs::write(suffixed.join("cover.jpg"), b"jpg").expect("cover");
    sab_mock.history_job(
        "SABnzbd_nzo_col",
        job_name,
        "Completed",
        &format!("/data/Downloads/complete/music/{job_name}.2"),
        128,
        "",
    );
    let source = UsenetSource::new(
        sab_queue(&sab_base, &dir).into(),
        Vec::new(),
        test_policy(),
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    let col_handle = SourceHandle {
        job_name: job_name.to_owned(),
        nzo_id: "SABnzbd_nzo_col".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    assert!(
        source
            .discard(&col_handle)
            .await
            .expect("discards suffixed")
    );
    assert!(!suffixed.exists(), "collision-suffixed job folder removed");
    assert!(sab_mock.state().history_slots.is_empty());

    // 2. Foreign folder name is left untouched on disk while history clears.
    let foreign = cat.join("someone-elses-album");
    std::fs::create_dir_all(&foreign).expect("foreign folder");
    std::fs::write(foreign.join("01.flac"), b"flac").expect("foreign file");
    sab_mock.history_job(
        "SABnzbd_nzo_for",
        "droppedneedle-foreign-0",
        "Completed",
        "/data/Downloads/complete/music/someone-elses-album",
        128,
        "",
    );
    let foreign_handle = SourceHandle {
        job_name: "droppedneedle-foreign-0".to_owned(),
        nzo_id: "SABnzbd_nzo_for".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    assert!(
        source
            .discard(&foreign_handle)
            .await
            .expect("foreign folder skips local remove")
    );
    assert!(
        foreign.join("01.flac").is_file(),
        "foreign folder must stay untouched"
    );

    // 3. ClientGone (NZBGet handle when only SABnzbd is configured) still returns Ok(true).
    let gone_handle = SourceHandle {
        job_name: "droppedneedle-gone-0".to_owned(),
        nzo_id: "42".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    assert!(
        source
            .discard(&gone_handle)
            .await
            .expect("ClientGone returns Ok(true)")
    );
}

fn slskd_source_for(
    mock: &MockSlskd,
    downloads: impl Into<droppedneedle_acquire::landing::DownloadsFolder>,
    journal: Arc<Journal>,
    targets: Arc<droppedneedle_acquire::target::Targets>,
) -> SlskdSource {
    let repo = SlskdRepository::new(
        SlskdClient::new(ReqwestSlskdHttp::new(
            reqwest::Client::new(),
            &mock.base_url(),
            MOCK_API_KEY,
        )),
        &mock.base_url(),
        MOCK_API_KEY,
        downloads,
        DownloadPolicy {
            search_timeout: Duration::from_secs(2),
            completion_grace: Duration::from_secs(2),
            poll_interval: Duration::from_millis(10),
            ..DownloadPolicy::default()
        },
        journal.db().clock().clone(),
    );
    SlskdSource::new(Arc::new(repo), journal, targets)
}

#[tokio::test]
async fn slskd_discard_removes_enqueued_files_and_empty_folders_while_keeping_siblings() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-ok");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-clean", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;

    // Case 1: album with disc subfolder, leftover track and sidecars -> all removed + empty folders rmdir'd.
    let disc_dir = mount.join("Dummy (1994)/Disc 1");
    std::fs::create_dir_all(&disc_dir).expect("disc dir");
    std::fs::write(disc_dir.join("01 Mysterons.flac"), b"flac-data").expect("track");
    std::fs::write(disc_dir.join("cover.jpg"), b"jpg").expect("cover");
    let track_remote = r"@@music\Dummy (1994)\Disc 1\01 Mysterons.flac".to_owned();
    let cover_remote = r"@@music\Dummy (1994)\Disc 1\cover.jpg".to_owned();
    mock.inject_transfer("peer", &track_remote, 9, "Completed, Succeeded", None, None);
    mock.inject_transfer("peer", &cover_remote, 3, "Completed, Succeeded", None, None);

    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());
    let handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![track_remote.clone(), cover_remote.clone()],
        sizes: vec![9, 3],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&handle).await.expect("discard succeeds"));
    assert!(!disc_dir.exists(), "empty disc folder removed");
    assert!(
        !mount.join("Dummy (1994)").exists(),
        "empty parent album folder removed"
    );
    assert!(mount.is_dir(), "mount root stays");
    let status = source.poll(&handle).await.expect("polls");
    assert!(
        status.succeeded_filenames.is_empty(),
        "slskd history cleared"
    );

    // Case 2: sibling unrelated file + size-mismatched file stay untouched and keep folder non-empty.
    let shared_dir = mount.join("Shared Album");
    std::fs::create_dir_all(&shared_dir).expect("shared dir");
    std::fs::write(shared_dir.join("01.flac"), b"good").expect("good");
    std::fs::write(shared_dir.join("02.flac"), b"wrong-length").expect("mismatch");
    std::fs::write(shared_dir.join("unrelated.txt"), b"keep me").expect("sibling");
    let good_remote = r"@@music\Shared Album\01.flac".to_owned();
    let mismatch_remote = r"@@music\Shared Album\02.flac".to_owned();
    mock.inject_transfer("peer", &good_remote, 4, "Completed, Succeeded", None, None);
    mock.inject_transfer(
        "peer",
        &mismatch_remote,
        999,
        "Completed, Succeeded",
        None,
        None,
    );
    let shared_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![good_remote, mismatch_remote],
        sizes: vec![4, 999],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        source
            .discard(&shared_handle)
            .await
            .expect("discard succeeds")
    );
    assert!(
        !shared_dir.join("01.flac").exists(),
        "matching file removed"
    );
    assert!(
        shared_dir.join("02.flac").is_file(),
        "size-mismatched file kept"
    );
    assert!(
        shared_dir.join("unrelated.txt").is_file(),
        "unrelated sibling kept"
    );
    assert!(shared_dir.is_dir(), "non-empty folder kept");
}

// Two attempts fetched the same track, and slskd filed each as a numbered
// copy (`{name}_{ticks}{ext}`) beside the other. The first attempt's
// cleanup removes the copy its landing read and leaves the second's, which
// that attempt may not have landed yet (#897).
#[tokio::test]
async fn slskd_discard_removes_only_the_copy_its_landing_read() {
    use droppedneedle_acquire::downloads::AttemptState;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-own-copy");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-copies", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;

    let album = mount.join("Dummy (1994)");
    std::fs::create_dir_all(&album).expect("album dir");
    let first = album.join("01 Mysterons_639000000000000001.flac");
    let second = album.join("01 Mysterons_639000000000000002.flac");
    std::fs::write(&first, b"flac-data").expect("first copy");
    std::fs::write(&second, b"flac-data").expect("second copy");
    let remote = r"@@music\Dummy (1994)\01 Mysterons.flac".to_owned();
    mock.inject_transfer("peer", &remote, 9, "Completed, Succeeded", None, None);

    let handle = |job: &str| SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![remote.clone()],
        sizes: vec![9],
        job_name: job.to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let (own, other) = (handle("slskd-own"), handle("slskd-other"));
    for (id, attempt) in [("a-own", &own), ("a-other", &other)] {
        let (id, job) = (id.to_owned(), attempt.job_name.clone());
        let json = serde_json::to_string(attempt).expect("handle encodes");
        journal
            .run("test.attempt", move |store| {
                store.insert_attempt(
                    &id,
                    "t-slskd-copies",
                    "soulseek",
                    0,
                    &job,
                    &json,
                    AttemptState::InUse,
                    1.0,
                )
            })
            .await
            .expect("attempt journals");
    }

    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets);
    let landed = source.landed(&own).await.expect("lands");
    assert_eq!(
        landed
            .files
            .iter()
            .map(|file| file.path.as_path())
            .collect::<Vec<_>>(),
        [first.as_path()]
    );

    assert!(source.discard(&own).await.expect("discard succeeds"));
    assert!(!first.exists(), "the copy this attempt read is removed");
    assert!(second.is_file(), "the other attempt's copy stays");

    // If a live sibling also recorded the same numbered copy in its
    // materialized_paths_json, discard must still protect it.
    let shared_sibling = handle("slskd-third");
    let shared_json = serde_json::to_string(&shared_sibling).expect("handle encodes");
    journal
        .run("test.attempt.third", move |store| {
            store.insert_attempt(
                "a-third",
                "t-slskd-copies",
                "soulseek",
                0,
                "slskd-third",
                &shared_json,
                AttemptState::InUse,
                1.0,
            )
        })
        .await
        .expect("third attempt journals");
    let landed_other = source.landed(&other).await.expect("other lands");
    let landed_third = source.landed(&shared_sibling).await.expect("third lands");
    assert_eq!(landed_other.files[0].path, second);
    assert_eq!(landed_third.files[0].path, second);

    assert!(source.discard(&other).await.expect("discard succeeds"));
    assert!(
        second.is_file(),
        "numbered copy recorded by an active sibling must stay on disk"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn slskd_discard_fails_closed_without_clearing_history_on_mount_faults() {
    use droppedneedle_acquire::downloads::SourceError;
    use droppedneedle_acquire::landing::DownloadsFolder;
    use std::os::unix::fs::PermissionsExt as _;

    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-faults");
    let journal = journal_with_task("t-slskd-fault", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;
    let remote = r"@@music\Dummy\cover.jpg".to_owned();
    mock.inject_transfer("peer", &remote, 3, "Completed, Succeeded", None, None);
    let handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![remote.clone()],
        sizes: vec![3],
        ..SourceHandle::new(SourceTag::Soulseek)
    };

    // 1. Missing/offline mount fails closed without clearing slskd transfer records.
    let offline = slskd_source_for(
        &mock,
        dir.join("missing-mount"),
        journal.clone(),
        targets.clone(),
    );
    let err = offline
        .discard(&handle)
        .await
        .expect_err("offline mount must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    let progress = offline.poll(&handle).await.expect("polls");
    assert_eq!(
        progress.succeeded_filenames,
        vec![remote.clone()],
        "slskd transfer record kept after offline mount fault"
    );

    // 2. Linked downloads subfolder fails closed without clearing slskd transfer records.
    let root = dir.join("root");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(outside.join("Dummy")).expect("outside");
    std::fs::write(outside.join("Dummy/cover.jpg"), b"jpg").expect("outside cover");
    std::os::unix::fs::symlink(&outside, root.join("sub")).expect("linked sub");
    let linked = slskd_source_for(
        &mock,
        DownloadsFolder::with_subpath(root, "sub"),
        journal.clone(),
        targets.clone(),
    );
    let err = linked
        .discard(&handle)
        .await
        .expect_err("linked subfolder must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    assert!(
        outside.join("Dummy/cover.jpg").is_file(),
        "linked target untouched"
    );
    let progress = linked.poll(&handle).await.expect("polls");
    assert_eq!(
        progress.succeeded_filenames,
        vec![remote.clone()],
        "slskd transfer record kept after linked subfolder fault"
    );

    // 3. Read-only folder fails closed without clearing slskd transfer records.
    let mount = dir.join("downloads");
    let album = mount.join("Dummy");
    std::fs::create_dir_all(&album).expect("album");
    std::fs::write(album.join("cover.jpg"), b"jpg").expect("cover");
    let _guard = RestoreMode(album.clone());
    std::fs::set_permissions(&album, std::fs::Permissions::from_mode(0o555)).expect("chmod 555");
    let ro = slskd_source_for(&mock, mount, journal, targets);
    let err = ro
        .discard(&handle)
        .await
        .expect_err("read-only folder must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    let progress = ro.poll(&handle).await.expect("polls");
    assert_eq!(
        progress.succeeded_filenames,
        vec![remote],
        "slskd transfer record kept after read-only fault"
    );
    drop(_guard);
    assert!(album.join("cover.jpg").is_file(), "read-only file stays");
}

#[tokio::test]
async fn slskd_discard_aborts_active_transfers_and_skips_disk_for_queued_only() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-states");
    let journal = journal_with_task("t-slskd-states", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;

    // 1. Queued-only transfer skips disk cleanup completely (works even on missing mount).
    let queued_remote = r"@@music\Dummy\01.flac".to_owned();
    mock.inject_transfer_progress(
        "peer",
        &queued_remote,
        100,
        0,
        "Queued, Remotely",
        None,
        None,
    );
    let offline_source = slskd_source_for(
        &mock,
        dir.join("missing-mount"),
        journal.clone(),
        targets.clone(),
    );
    let queued_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![queued_remote.clone()],
        sizes: vec![100],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        offline_source
            .discard(&queued_handle)
            .await
            .expect("queued-only discard skips missing mount")
    );
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    assert!(
        client
            .get_downloads("peer")
            .await
            .expect("downloads")
            .is_empty(),
        "queued transfer cleared in slskd"
    );

    // 2. Active transfer alongside a completed file: aborts active transfer, removes completed file, clears slskd.
    let mount = dir.join("downloads");
    let album = mount.join("Mixed");
    std::fs::create_dir_all(&album).expect("album");
    std::fs::write(album.join("01.flac"), b"done").expect("done file");
    let done_remote = r"@@music\Mixed\01.flac".to_owned();
    let active_remote = r"@@music\Mixed\02.flac".to_owned();
    mock.inject_transfer("peer", &done_remote, 4, "Completed, Succeeded", None, None);
    mock.inject_transfer_progress("peer", &active_remote, 100, 50, "InProgress", None, None);
    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());
    let mixed_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![done_remote, active_remote],
        sizes: vec![4, 100],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        source
            .discard(&mixed_handle)
            .await
            .expect("mixed discard succeeds")
    );
    assert!(!album.join("01.flac").exists(), "completed file removed");
    assert!(!album.exists(), "empty album folder removed");
    assert!(
        client
            .get_downloads("peer")
            .await
            .expect("downloads")
            .is_empty(),
        "both active and completed transfers cleared in slskd"
    );

    // 3. Already-purged slskd history (matched_transfers == 0, e.g. 90-day expiry): still removes files on disk.
    let expired_dir = mount.join("Expired");
    std::fs::create_dir_all(&expired_dir).expect("expired dir");
    std::fs::write(expired_dir.join("01.flac"), b"old!").expect("old file");
    let expired_handle = SourceHandle {
        username: "ghost".to_owned(),
        filenames: vec![r"@@music\Expired\01.flac".to_owned()],
        sizes: vec![4],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        source
            .discard(&expired_handle)
            .await
            .expect("expired discard succeeds")
    );
    assert!(
        !expired_dir.exists(),
        "expired file and empty folder removed"
    );

    // 4. Empty filenames handle skips disk without faulting on missing mount.
    let empty_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: Vec::new(),
        sizes: Vec::new(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        offline_source
            .discard(&empty_handle)
            .await
            .expect("empty handle succeeds")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn slskd_discard_protects_unrelated_copies_keeps_completed_on_abort_fault_and_preserves_peer_dir()
 {
    use droppedneedle_acquire::downloads::SourceError;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-regression");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-reg", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;

    // 1. Already-removed imported track in Dummy (1994)/01.flac must NOT delete a same-named,
    // same-sized User Manual Copy/01.flac or flat 01.flac.
    let imported_dir = mount.join("Dummy (1994)");
    let manual_dir = mount.join("User Manual Copy");
    std::fs::create_dir_all(&imported_dir).expect("imported dir");
    std::fs::create_dir_all(&manual_dir).expect("manual dir");
    std::fs::write(imported_dir.join("cover.jpg"), b"jpg").expect("leftover cover");
    std::fs::write(manual_dir.join("01.flac"), b"same6b").expect("manual copy");
    std::fs::write(mount.join("01.flac"), b"same6b").expect("flat copy");

    let track_remote = r"@@music\Dummy (1994)\01.flac".to_owned();
    let cover_remote = r"@@music\Dummy (1994)\cover.jpg".to_owned();
    mock.inject_transfer("peer", &track_remote, 6, "Completed, Succeeded", None, None);
    mock.inject_transfer("peer", &cover_remote, 3, "Completed, Succeeded", None, None);
    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());
    let handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![track_remote, cover_remote],
        sizes: vec![6, 3],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&handle).await.expect("discard succeeds"));
    assert!(
        !imported_dir.exists(),
        "leftover cover and empty album folder removed"
    );
    assert!(
        manual_dir.join("01.flac").is_file(),
        "unrelated User Manual Copy/01.flac must never be deleted"
    );
    assert!(
        mount.join("01.flac").is_file(),
        "unrelated flat 01.flac must never be deleted"
    );

    // 2. Active + completed transfer on an offline mount: active transfer is aborted while the
    // completed transfer record stays in slskd and discard returns Err(SourceError::LocalFault).
    let done_remote = r"@@music\HalfDone\01.flac".to_owned();
    let active_remote = r"@@music\HalfDone\02.flac".to_owned();
    mock.inject_transfer("peer", &done_remote, 6, "Completed, Succeeded", None, None);
    mock.inject_transfer_progress("peer", &active_remote, 100, 40, "InProgress", None, None);
    let offline_source = slskd_source_for(
        &mock,
        dir.join("missing-mount"),
        journal.clone(),
        targets.clone(),
    );
    let mixed_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![done_remote.clone(), active_remote.clone()],
        sizes: vec![6, 100],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let err = offline_source
        .discard(&mixed_handle)
        .await
        .expect_err("offline mount must fail closed");
    assert!(
        matches!(err, SourceError::LocalFault(_)),
        "expected LocalFault, got {err:?}"
    );
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    let remaining = client.get_downloads("peer").await.expect("downloads");
    let remaining_names: Vec<&str> = remaining.iter().map(|t| t.filename.as_str()).collect();
    assert_eq!(
        remaining_names,
        vec![done_remote.as_str()],
        "active transfer aborted while completed transfer record stays intact"
    );

    // 3. Sibling album under {mount}/alice/Album B/ preserves {mount}/alice/ while removing
    // {mount}/alice/Album A/.
    let alice_a = mount.join("alice/Album A");
    let alice_b = mount.join("alice/Album B");
    std::fs::create_dir_all(&alice_a).expect("alice album a");
    std::fs::create_dir_all(&alice_b).expect("alice album b");
    std::fs::write(alice_a.join("01.flac"), b"tracka").expect("track a");
    std::fs::write(alice_b.join("01.flac"), b"trackb").expect("track b");
    let alice_remote = r"@@music\Album A\01.flac".to_owned();
    mock.inject_transfer(
        "alice",
        &alice_remote,
        6,
        "Completed, Succeeded",
        None,
        None,
    );
    let alice_handle = SourceHandle {
        username: "alice".to_owned(),
        filenames: vec![alice_remote],
        sizes: vec![6],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        source
            .discard(&alice_handle)
            .await
            .expect("alice discard succeeds")
    );
    assert!(!alice_a.exists(), "alice/Album A removed");
    assert!(mount.join("alice").is_dir(), "alice peer dir preserved");
    assert!(
        alice_b.join("01.flac").is_file(),
        "sibling album under alice/Album B preserved"
    );

    // 4. Partial batch (01.flac succeeded, 02.flac errored) only cleans succeeded files and never
    // removes an unrelated same-named file on disk for the errored entry.
    let partial_dir = mount.join("Partial");
    std::fs::create_dir_all(&partial_dir).expect("partial dir");
    std::fs::write(partial_dir.join("01.flac"), b"good11").expect("good11");
    std::fs::write(partial_dir.join("02.flac"), b"keep22").expect("keep22");
    let partial_ok = r"@@music\Partial\01.flac".to_owned();
    let partial_err = r"@@music\Partial\02.flac".to_owned();
    mock.inject_transfer("peer", &partial_ok, 6, "Completed, Succeeded", None, None);
    mock.inject_transfer("peer", &partial_err, 6, "Completed, Errored", None, None);
    let partial_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![partial_ok.clone(), partial_ok, partial_err],
        sizes: vec![0, 6, 6],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(
        source
            .discard(&partial_handle)
            .await
            .expect("partial discard succeeds")
    );
    assert!(
        !partial_dir.join("01.flac").exists(),
        "succeeded file removed (dedup kept positive size)"
    );
    assert!(
        partial_dir.join("02.flac").is_file(),
        "errored file in partial batch is never hunted on disk"
    );
}

/// Files under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("source folder reads") {
        let path = entry.expect("entry reads").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Each line of code in the acquire crate, as (file relative to the crate's
/// source folder, line number, trimmed text). Comments and the unit tests
/// at the end of a file are left out.
fn acquire_code() -> Vec<(String, usize, String)> {
    let root = repo().join("server/acquire/src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut lines = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .expect("under the root")
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&file).expect("file reads");
        for (number, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("#[cfg(test)]") {
                // Unit tests sit at the end of a file.
                break;
            }
            if code.starts_with("//") {
                continue;
            }
            lines.push((relative.clone(), number + 1, code.to_owned()));
        }
    }
    lines
}

/// A source's stored text is written and read only by `SourceTag`: no
/// other acquire code spells `"soulseek"` or `"usenet"`. Only the wiring
/// reads which Usenet backend is chosen, to build the indexer list; every
/// search goes through the indexer seam.
#[test]
fn acquire_source_gates() {
    let lines = acquire_code();
    // The one conversion.
    let tag_file = "downloads/source_tag.rs";
    // Allowed lines, with the reason: Prowlarr's `protocol` field and slskd's
    // 500 error bodies are third-party wire values, not our stored text.
    let allowed = [
        (
            "usenet/prowlarr.rs",
            "if !release.protocol.eq_ignore_ascii_case(\"usenet\") {",
        ),
        ("slskd/client.rs", "|| lower.contains(\"soulseek\")"),
    ];
    let found: Vec<String> = lines
        .iter()
        .filter(|(file, _, code)| {
            file != tag_file
                && (code.contains("\"soulseek\"") || code.contains("\"usenet\""))
                && !allowed.contains(&(file.as_str(), code.as_str()))
        })
        .map(|(file, number, code)| format!("{file}:{number}: {code}"))
        .collect();
    assert!(
        found.is_empty(),
        "source text outside SourceTag:\n{}",
        found.join("\n")
    );

    let found: Vec<String> = lines
        .iter()
        .filter(|(file, _, code)| file != "wiring.rs" && code.contains("UsenetBackend::"))
        .map(|(file, number, code)| format!("{file}:{number}: {code}"))
        .collect();
    assert!(
        found.is_empty(),
        "Usenet backend matched outside the wiring:\n{}",
        found.join("\n")
    );
}

#[tokio::test]
async fn slskd_progress_verifies_audio_on_disk_when_transfers_vanish() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-disk-fallback");
    let mount = dir.join("downloads");
    let album = mount.join("Album");
    std::fs::create_dir_all(&album).expect("album dir");
    std::fs::write(album.join("01 One.flac"), b"1234567890").expect("track 1");
    std::fs::write(album.join("02 Two.flac"), b"abcdefghijkl").expect("track 2");

    let journal = journal_with_task("t-disk-fallback", "Artist", "Album").await;
    let targets = no_targets(&journal).await;
    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());

    let f1 = r"@@music\Album\01 One.flac".to_owned();
    let f2 = r"@@music\Album\02 Two.flac".to_owned();
    // 0 transfers in slskd, distinct exact-size non-symlink audio files on disk -> completed!
    let handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![f1.clone(), f2.clone()],
        sizes: vec![10, 12],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let progress = source.poll(&handle).await.expect("poll succeeds");
    assert!(progress.all_terminal, "disk fallback marks terminal");
    assert!(progress.all_succeeded, "disk fallback marks succeeded");
    assert_eq!(progress.files_completed, 2);
    assert_eq!(progress.files_failed, 0);
    assert_eq!(progress.downloaded_bytes, 22);
    assert_eq!(progress.total_bytes, Some(22));
    assert_eq!(progress.succeeded_filenames, vec![f1.clone(), f2.clone()]);

    // Short handle.sizes (sizes.len() < filenames.len()) must fail closed.
    let short_sizes = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![f1.clone(), f2.clone()],
        sizes: vec![10],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let p_short = source.poll(&short_sizes).await.expect("poll succeeds");
    assert!(!p_short.all_terminal, "short sizes must not upgrade");

    // Truncated file under {mount}/{username}/ must fail closed.
    let user_dir = mount.join("trunc_peer/StubAlbum");
    std::fs::create_dir_all(&user_dir).expect("user dir");
    std::fs::write(user_dir.join("01 Stub.flac"), b"short").expect("stub");
    let stub_handle = SourceHandle {
        username: "trunc_peer".to_owned(),
        filenames: vec![r"@@music\StubAlbum\01 Stub.flac".to_owned()],
        sizes: vec![100],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let p_stub = source.poll(&stub_handle).await.expect("poll succeeds");
    assert!(!p_stub.all_terminal, "truncated file must not upgrade");

    // Two distinct handle filenames resolving to the same single file on disk must fail closed.
    let dup_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![
            r"@@music\Album\01 One.flac".to_owned(),
            r"@@other\Album\01 One.flac".to_owned(),
        ],
        sizes: vec![10, 10],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let p_dup = source.poll(&dup_handle).await.expect("poll succeeds");
    assert!(
        !p_dup.all_terminal,
        "duplicate resolved path must not upgrade"
    );

    // Live Queued, Remotely transfers for all audio files must NOT trigger disk fallback
    // even when exact-size files already exist on disk.
    mock.inject_transfer_progress("peer", &f1, 10, 0, "Queued, Remotely", None, None);
    mock.inject_transfer_progress("peer", &f2, 12, 0, "Queued, Remotely", None, None);
    let p_queued = source.poll(&handle).await.expect("poll succeeds");
    assert!(
        !p_queued.all_terminal,
        "queued live transfers must not complete prematurely from files on disk"
    );
    assert!(!p_queued.all_succeeded);

    // An explicit transfer failure must NOT be overwritten into all_succeeded by disk fallback.
    mock.reset();
    mock.inject_transfer_progress("peer", &f1, 10, 0, "Completed, Errored", None, None);
    let p_failed = source.poll(&handle).await.expect("poll succeeds");
    assert!(
        !p_failed.all_succeeded,
        "explicit transfer failure must not be overwritten into all_succeeded"
    );
}

#[tokio::test]
async fn slskd_discard_skips_files_owned_by_active_sibling_attempt() {
    use droppedneedle_acquire::downloads::AttemptState;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-sibling");
    let mount = dir.join("downloads");
    let album = mount.join("Album");
    std::fs::create_dir_all(&album).expect("album dir");
    let track1 = album.join("01.flac");
    let track2 = album.join("02.flac");
    std::fs::write(&track1, b"123456").expect("track 1");
    std::fs::write(&track2, b"abcdef").expect("track 2");

    let journal = journal_with_task("t-sibling", "Artist", "Album").await;
    let targets = no_targets(&journal).await;

    // Cross-peer sibling with empty job_name: peerB holds Music\Album\01.flac under {mount}/Album/01.flac.
    let sibling_cross = SourceHandle {
        username: "peerB".to_owned(),
        filenames: vec![r"FLAC\Album\01.flac".to_owned()],
        sizes: vec![6],
        job_name: String::new(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    // Same-peer sibling with empty job_name holding 02.flac.
    let sibling_same = SourceHandle {
        username: "peerA".to_owned(),
        filenames: vec![r"Music\Album\02.flac".to_owned()],
        sizes: vec![6],
        job_name: String::new(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    for (id, sib) in [
        ("a-sib-cross", &sibling_cross),
        ("a-sib-same", &sibling_same),
    ] {
        let id = id.to_owned();
        let json = serde_json::to_string(sib).expect("encode");
        journal
            .run("test.seed_sib", move |store| {
                store.insert_attempt(
                    &id,
                    "t-sibling",
                    "soulseek",
                    1,
                    "",
                    &json,
                    AttemptState::InUse,
                    2.0,
                )
            })
            .await
            .expect("insert sibling");
    }

    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets);
    // Attempt 1 (peerA, empty job_name, no stored_paths) discards: must NOT delete either sibling file.
    let attempt1 = SourceHandle {
        username: "peerA".to_owned(),
        filenames: vec![
            r"Music\Album\01.flac".to_owned(),
            r"Music\Album\02.flac".to_owned(),
        ],
        sizes: vec![6, 6],
        job_name: String::new(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&attempt1).await.expect("discard succeeds"));
    assert!(
        track1.is_file(),
        "cross-peer sibling file in shared leaf dir must not be deleted"
    );
    assert!(
        track2.is_file(),
        "same-peer sibling file must not be deleted"
    );
}

#[tokio::test]
async fn soulseek_and_usenet_enforce_ignored_terms_required_terms_and_max_size_mb() {
    use droppedneedle_acquire::downloads::SourceError;
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::search_jobs::candidates::{CandidateRefusal, CandidateTier};
    use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};
    use droppedneedle_kernel::runtime_config::sections::DownloadPolicy as SavedPolicy;

    let mb = 1024 * 1024_i64;
    let saved_slskd = SavedPolicy {
        max_size_mb: 100,
        ignored_terms: vec!["  Vinyl  ".to_owned(), String::new()],
        required_terms: vec!["  WEB  ".to_owned()],
        ..SavedPolicy::default()
    };
    let slskd_policy = DownloadPolicy {
        search_timeout: Duration::from_secs(2),
        completion_grace: Duration::from_secs(2),
        poll_interval: Duration::from_millis(10),
        ..DownloadPolicy::from_saved(&saved_slskd)
    };

    // --- Soulseek ---
    let mock = MockSlskd::start().await.expect("mock starts");
    let peer_entry = |peer: &str, path: &str, size: i64| {
        json!({
            "username": peer,
            "hasFreeUploadSlot": true,
            "uploadSpeed": 1_000_000,
            "queueLength": 0,
            "fileCount": 1,
            "lockedFileCount": 0,
            "lockedFiles": [],
            "token": 1,
            "files": [{
                "filename": path,
                "size": size,
                "extension": "flac",
                "bitDepth": 16,
                "sampleRate": 44_100,
                "length": 300
            }]
        })
    };
    let clean = peer_entry(
        "clean-peer",
        r"D:\Share\Vinyl\Portishead\Dummy (WEB)\01 Mysterons.flac",
        30 * mb,
    );
    let ignored_leaf = peer_entry(
        "ignored-leaf",
        r"D:\Share\Portishead\Dummy (WEB) (Vinyl Rip)\01 Mysterons.flac",
        30 * mb,
    );
    let ignored_file = peer_entry(
        "ignored-file",
        r"D:\Share\Portishead\Dummy (WEB)\01 Mysterons (Vinyl).flac",
        30 * mb,
    );
    let missing_req = peer_entry(
        "missing-req",
        r"D:\Share\WEB\Portishead\Dummy (CD)\01 Mysterons.flac",
        30 * mb,
    );
    let over_cap = peer_entry(
        "over-cap",
        r"D:\Share\Portishead\Dummy (WEB)\01 Mysterons.flac",
        150 * mb,
    );

    mock.script_responses(vec![
        over_cap.clone(),
        ignored_leaf.clone(),
        ignored_file.clone(),
        missing_req.clone(),
        clean.clone(),
    ]);

    let dir = ScratchDir::new("policy-terms-size");
    let mount = dir.join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");
    let make_slskd = |policy: DownloadPolicy, journal: Arc<Journal>, targets| {
        let repo = SlskdRepository::new(
            SlskdClient::new(ReqwestSlskdHttp::new(
                reqwest::Client::new(),
                &mock.base_url(),
                MOCK_API_KEY,
            )),
            &mock.base_url(),
            MOCK_API_KEY,
            mount.clone(),
            policy,
            Arc::new(ManualClock::at(1_700_000_000_000)),
        );
        SlskdSource::new(Arc::new(repo), journal, targets)
    };

    let journal = journal_with_task("t-slskd-auto", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;
    let source = make_slskd(slskd_policy.clone(), journal.clone(), targets.clone());

    // Manual search: clean candidate first, refused candidates after with exact codes.
    let target = SearchTarget {
        artist: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        release_group_mbid: String::new(),
        year: Some(1994),
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let listed = source.search(&target).await.expect("manual search");
    assert_eq!(listed.len(), 5);
    assert_eq!(listed[0].view.username.as_deref(), Some("clean-peer"));
    assert!(!listed[0].is_refused());
    let refused_by_peer: HashMap<&str, (CandidateTier, Vec<CandidateRefusal>)> = listed[1..]
        .iter()
        .map(|cand| {
            (
                cand.view.username.as_deref().unwrap_or_default(),
                (cand.view.tier, cand.view.refusal.clone()),
            )
        })
        .collect();
    assert_eq!(
        refused_by_peer["over-cap"],
        (CandidateTier::Refused, vec![CandidateRefusal::OverSizeCap])
    );
    assert_eq!(
        refused_by_peer["ignored-leaf"],
        (CandidateTier::Refused, vec![CandidateRefusal::IgnoredTerm])
    );
    assert_eq!(
        refused_by_peer["ignored-file"],
        (CandidateTier::Refused, vec![CandidateRefusal::IgnoredTerm])
    );
    assert_eq!(
        refused_by_peer["missing-req"],
        (
            CandidateTier::Refused,
            vec![CandidateRefusal::RequiredTermMissing]
        )
    );

    // Automatic enqueue skips all refused folders and picks clean-peer.
    let handle = source.enqueue("t-slskd-auto", 0).await.expect("auto pick");
    assert_eq!(handle.username, "clean-peer");

    // Confirmed manual pick of a refused Soulseek candidate succeeds.
    let jobs = JobStore::new(journal.db().clone());
    jobs.insert(NewJob {
        id: "job-slskd-refused".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        year: Some(1994),
        release_group_mbid: Some("rg-1".to_owned()),
        release_mbid: None,
    })
    .await
    .expect("job inserts");
    let refused_idx = listed
        .iter()
        .position(|c| c.view.username.as_deref() == Some("ignored-leaf"))
        .expect("ignored-leaf listed");
    jobs.finish(
        "job-slskd-refused",
        JobStatus::Completed,
        JobPayload {
            candidates: listed.clone(),
            ..JobPayload::default()
        },
        None,
    )
    .await
    .expect("job finishes");
    journal
        .run("test.seed_manual_slskd", move |store| {
            store.insert_task(
                &NewTask {
                    id: "t-slskd-manual".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_title: "Dummy".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_700_000_000.0,
            )?;
            store.link_candidate(
                "t-slskd-manual",
                &SourceTag::Soulseek.to_string(),
                Some("ignored-leaf"),
                "job-slskd-refused",
                refused_idx as i64,
                true,
                1_700_000_000.0,
            )
        })
        .await
        .expect("manual task links");
    let manual_handle = source
        .enqueue("t-slskd-manual", 0)
        .await
        .expect("confirmed manual pick succeeds");
    assert_eq!(manual_handle.username, "ignored-leaf");
    assert!(manual_handle.pinned);

    // Cached Soulseek failover refuses a cached candidate that fails a tightened policy.
    let loose_source = make_slskd(
        DownloadPolicy {
            search_timeout: Duration::from_secs(2),
            completion_grace: Duration::from_secs(2),
            poll_interval: Duration::from_millis(10),
            ..DownloadPolicy::default()
        },
        journal.clone(),
        targets.clone(),
    );
    let loose_listed = loose_source.search(&target).await.expect("loose search");
    // Place a distinct initial candidate at index 0, followed by all 4 disallowed
    // peers and clean-peer last, so failover walks every policy-refused peer
    // before accepting clean-peer without falling back to a live search.
    let mut initial = loose_listed
        .iter()
        .find(|c| c.view.username.as_deref() == Some("over-cap"))
        .expect("over-cap candidate")
        .clone();
    initial.view.username = Some("initial-peer".to_owned());
    if let droppedneedle_acquire::search_jobs::candidates::Pin::Soulseek { username, .. } =
        &mut initial.pin
    {
        *username = "initial-peer".to_owned();
    }
    let mut failover_candidates = vec![initial];
    for wanted_peer in [
        "over-cap",
        "ignored-leaf",
        "ignored-file",
        "missing-req",
        "clean-peer",
    ] {
        failover_candidates.push(
            loose_listed
                .iter()
                .find(|c| c.view.username.as_deref() == Some(wanted_peer))
                .unwrap_or_else(|| panic!("missing {wanted_peer} candidate"))
                .clone(),
        );
    }
    for (idx, cand) in failover_candidates.iter_mut().enumerate() {
        cand.view.candidate_index = idx;
    }
    jobs.insert(NewJob {
        id: "job-slskd-failover".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        year: Some(1994),
        release_group_mbid: Some("rg-1".to_owned()),
        release_mbid: None,
    })
    .await
    .expect("failover job inserts");
    jobs.finish(
        "job-slskd-failover",
        JobStatus::Completed,
        JobPayload {
            candidates: failover_candidates,
            ..JobPayload::default()
        },
        None,
    )
    .await
    .expect("failover job finishes");
    journal
        .run("test.seed_failover_slskd", move |store| {
            store.insert_task(
                &NewTask {
                    id: "t-slskd-failover".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_title: "Dummy".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_700_000_000.0,
            )?;
            store.link_candidate(
                "t-slskd-failover",
                &SourceTag::Soulseek.to_string(),
                Some("initial-peer"),
                "job-slskd-failover",
                0,
                false,
                1_700_000_000.0,
            )
        })
        .await
        .expect("failover task links");
    // Reset mock with empty responses and build a fresh SlskdSource (empty 5-min
    // search cache) so any fallback to live search fails with NoSource instead of
    // silently passing. cached_soulseek_allowed must skip over-cap, ignored-leaf,
    // ignored-file, and missing-req, then accept clean-peer directly from cache.
    mock.reset();
    let failover_source = make_slskd(slskd_policy.clone(), journal.clone(), targets.clone());
    let failover_handle = failover_source
        .enqueue("t-slskd-failover", 1)
        .await
        .expect("cached failover picks only allowed peer without live search");
    assert_eq!(failover_handle.username, "clean-peer");
    assert!(!failover_handle.pinned);
    assert!(
        mock.search_texts().is_empty(),
        "cached failover must not trigger a live slskd search, got {:?}",
        mock.search_texts()
    );

    // When only refused folders exist on Soulseek, automatic enqueue rejects with NothingAllowed.
    mock.reset();
    mock.script_responses(vec![
        over_cap.clone(),
        ignored_leaf.clone(),
        missing_req.clone(),
    ]);
    let only_refused_journal = journal_with_task("t-slskd-none", "Portishead", "Dummy").await;
    let only_refused_source = make_slskd(
        slskd_policy.clone(),
        only_refused_journal.clone(),
        no_targets(&only_refused_journal).await,
    );
    let err = only_refused_source
        .enqueue("t-slskd-none", 0)
        .await
        .expect_err("only refused folders");
    assert!(
        matches!(
            err,
            SourceError::Rejected {
                reason: Reason::NothingAllowed,
                ..
            }
        ),
        "expected NothingAllowed, got {err:?}"
    );

    // Huge max_size_mb = u64::MAX does not overflow on Soulseek.
    let huge_slskd = make_slskd(
        DownloadPolicy {
            max_size_mb: u64::MAX,
            ..DownloadPolicy::default()
        },
        only_refused_journal.clone(),
        no_targets(&only_refused_journal).await,
    );
    let huge_listed = huge_slskd.search(&target).await.expect("u64::MAX search");
    assert!(huge_listed.iter().all(|c| !c.is_refused()));

    // --- Usenet ---
    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    let nzb_url = format!("{sab_base}/nzb/good");
    let build_feed = |items: Vec<(&str, &str, u64)>| {
        let mut xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>
  <newznab:response offset="0" total="4"/>"#,
        );
        for (title, guid, size) in items {
            xml.push_str(&format!(
                r#"
  <item>
   <title>{title}</title>
   <guid>{guid}</guid>
   <enclosure url="{nzb_url}" length="{size}" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="{size}"/>
   <newznab:attr name="files" value="12"/>
  </item>"#
            ));
        }
        xml.push_str("\n </channel>\n</rss>");
        Router::new().route(
            "/api",
            get(move || {
                let body = xml.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/rss+xml")],
                        body,
                    )
                }
            }),
        )
    };
    let (feed_base, _feed_server) = serve_loopback(build_feed(vec![
        (
            "Portishead - Dummy (1994) [WEB] [Vinyl] [FLAC]",
            "u-ignored",
            300 * 1024 * 1024,
        ),
        (
            "Portishead - Dummy (1994) [CD] [FLAC]",
            "u-missing",
            300 * 1024 * 1024,
        ),
        (
            "Portishead - Dummy (1994) [WEB] [FLAC] 24bit",
            "u-oversize",
            700 * 1024 * 1024,
        ),
        (
            "Portishead - Dummy (1994) [WEB] [FLAC]",
            "u-clean",
            300 * 1024 * 1024,
        ),
    ]))
    .await
    .expect("feed serves");

    let usenet_policy = UsenetPolicy {
        max_size_mb: 500,
        ignored_terms: vec!["vinyl".to_owned()],
        required_terms: vec!["web".to_owned()],
        ..test_policy()
    };
    let build_usenet = |feed_url: &str, policy: UsenetPolicy, journal: Arc<Journal>, targets| {
        let entry = NewznabIndexerEntry {
            client: newznab_indexers().client("idx", "Idx", &format!("{feed_url}/api"), "KEY"),
            id: "idx".to_owned(),
            name: "Idx".to_owned(),
            categories: vec![3000, 3040],
            enabled: true,
            priority: 1,
            limit: 100,
        };
        let indexer: Arc<dyn Indexer> = Arc::new(NewznabIndexer::new(
            vec![entry],
            Duration::from_secs(60),
            WAIT,
        ));
        let sab_client = SabnzbdClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            &sab_base,
            "SABKEY",
            1,
            Duration::from_millis(10),
        );
        let sab_queue = Arc::new(SabnzbdQueue::new(
            sab_client,
            &sab_base,
            "SABKEY",
            mount.clone(),
            policy.clone(),
        ));
        UsenetSource::new(
            UsenetClients::new(UsenetQueue::Sabnzbd(sab_queue), None),
            vec![indexer],
            policy,
            journal,
            None,
            targets,
        )
    };

    let u_journal = journal_with_task("t-usenet-auto", "Portishead", "Dummy").await;
    let u_targets = no_targets(&u_journal).await;
    let u_source = build_usenet(
        &feed_base,
        usenet_policy.clone(),
        u_journal.clone(),
        u_targets.clone(),
    );

    // Manual search: clean release first, 3 refused releases after with exact codes.
    let u_listed = u_source.search(&target).await.expect("usenet search");
    assert_eq!(u_listed.len(), 4);
    assert_eq!(
        u_listed[0].view.title,
        "Portishead - Dummy (1994) [WEB] [FLAC]"
    );
    assert!(!u_listed[0].is_refused());
    let u_refused: HashMap<&str, (CandidateTier, Vec<CandidateRefusal>)> = u_listed[1..]
        .iter()
        .map(|cand| {
            (
                cand.view.title.as_str(),
                (cand.view.tier, cand.view.refusal.clone()),
            )
        })
        .collect();
    assert_eq!(
        u_refused["Portishead - Dummy (1994) [WEB] [Vinyl] [FLAC]"],
        (CandidateTier::Refused, vec![CandidateRefusal::IgnoredTerm])
    );
    assert_eq!(
        u_refused["Portishead - Dummy (1994) [CD] [FLAC]"],
        (
            CandidateTier::Refused,
            vec![CandidateRefusal::RequiredTermMissing]
        )
    );
    assert_eq!(
        u_refused["Portishead - Dummy (1994) [WEB] [FLAC] 24bit"],
        (CandidateTier::Refused, vec![CandidateRefusal::OverSizeCap])
    );

    // Automatic enqueue skips refused releases and picks the clean release.
    let u_handle = u_source
        .enqueue("t-usenet-auto", 0)
        .await
        .expect("usenet auto pick");
    assert_eq!(
        u_handle.release_identity,
        usenet_identity("Portishead - Dummy (1994) [WEB] [FLAC]", 300 * 1024 * 1024)
    );

    // Confirmed manual pick of a refused Usenet candidate succeeds.
    let u_jobs = JobStore::new(u_journal.db().clone());
    u_jobs
        .insert(NewJob {
            id: "job-usenet-refused".to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "Portishead".to_owned(),
            album_title: "Dummy".to_owned(),
            year: Some(1994),
            release_group_mbid: Some("rg-1".to_owned()),
            release_mbid: None,
        })
        .await
        .expect("usenet job inserts");
    let u_refused_idx = u_listed
        .iter()
        .position(|c| c.view.title == "Portishead - Dummy (1994) [WEB] [Vinyl] [FLAC]")
        .expect("vinyl release listed");
    u_jobs
        .finish(
            "job-usenet-refused",
            JobStatus::Completed,
            JobPayload {
                candidates: u_listed.clone(),
                ..JobPayload::default()
            },
            None,
        )
        .await
        .expect("usenet job finishes");
    u_journal
        .run("test.seed_manual_usenet", move |store| {
            store.insert_task(
                &NewTask {
                    id: "t-usenet-manual".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_title: "Dummy".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_700_000_000.0,
            )?;
            store.link_candidate(
                "t-usenet-manual",
                &SourceTag::Usenet.to_string(),
                None,
                "job-usenet-refused",
                u_refused_idx as i64,
                true,
                1_700_000_000.0,
            )
        })
        .await
        .expect("manual usenet task links");
    let u_manual = u_source
        .enqueue("t-usenet-manual", 0)
        .await
        .expect("confirmed manual usenet pick succeeds");
    assert!(u_manual.pinned);
    assert_eq!(
        u_manual.release_identity,
        usenet_identity(
            "Portishead - Dummy (1994) [WEB] [Vinyl] [FLAC]",
            300 * 1024 * 1024
        )
    );

    // When only refused Usenet releases exist, automatic enqueue rejects with NothingAllowed.
    let (only_refused_feed, _only_refused_server) = serve_loopback(build_feed(vec![
        (
            "Portishead - Dummy (1994) [WEB] [Vinyl] [FLAC]",
            "u-ignored",
            300 * 1024 * 1024,
        ),
        (
            "Portishead - Dummy (1994) [CD] [FLAC]",
            "u-missing",
            300 * 1024 * 1024,
        ),
        (
            "Portishead - Dummy (1994) [WEB] [FLAC] 24bit",
            "u-oversize",
            700 * 1024 * 1024,
        ),
    ]))
    .await
    .expect("refused feed serves");
    let u_none_journal = journal_with_task("t-usenet-none", "Portishead", "Dummy").await;
    let u_none_source = build_usenet(
        &only_refused_feed,
        usenet_policy,
        u_none_journal.clone(),
        no_targets(&u_none_journal).await,
    );
    let u_err = u_none_source
        .enqueue("t-usenet-none", 0)
        .await
        .expect_err("only refused usenet releases");
    assert!(
        matches!(
            u_err,
            SourceError::Rejected {
                reason: Reason::NothingAllowed,
                ..
            }
        ),
        "expected NothingAllowed, got {u_err:?}"
    );

    // Huge max_size_mb = u64::MAX does not overflow on Usenet.
    let huge_usenet = build_usenet(
        &only_refused_feed,
        UsenetPolicy {
            max_size_mb: u64::MAX,
            ..test_policy()
        },
        u_none_journal.clone(),
        no_targets(&u_none_journal).await,
    );
    let huge_u_listed = huge_usenet.search(&target).await.expect("u64::MAX usenet");
    assert!(huge_u_listed.iter().all(|c| !c.is_refused()));
}

/// The leftover sweep bounds reading by its byte budget (between downloads and
/// mid-download on multi-copy files), guards against empty/unmounted folders,
/// propagates failure across duplicate handles sharing a file, and respects
/// both claimed handle names and claimed materialized paths (#897).
#[tokio::test]
async fn the_leftover_sweep_stops_at_its_read_budget_and_goes_on_from_there() {
    use std::time::SystemTime;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-leftover-budget");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-budget", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;
    let album = mount.join("Dummy (1994)");
    std::fs::create_dir_all(&album).expect("album folder");
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    let write_old = |name: &str| {
        let path = album.join(name);
        std::fs::write(&path, b"flac-data").expect("copy");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(old))
            .expect("old");
        path
    };

    // Three finished downloads of one nine-byte file each, every file
    // left as two numbered copies with the same bytes.
    let mut handles = Vec::new();
    let mut extra_copies = Vec::new();
    for name in ["01 Mysterons", "02 Strangers", "03 Glory Box"] {
        for n in 1..=2 {
            let path = write_old(&format!("{name}_63900000000000000{n}.flac"));
            if n == 2 {
                extra_copies.push(path);
            }
        }
        handles.push(SourceHandle {
            username: "peer".to_owned(),
            filenames: vec![format!(r"@@music\Dummy (1994)\{name}.flac")],
            sizes: vec![9],
            ..SourceHandle::new(SourceTag::Soulseek)
        });
    }

    // One comparison of these files reads 18 bytes: the budget.
    let source = droppedneedle_acquire::test_support::with_leftover_read_budget(
        slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone()),
        18,
    );
    assert_eq!(
        source.sweep_leftovers(&handles, &[], &[]).await,
        [LeftoverCheck::Done],
        "only the first download is looked at, and it is done"
    );
    assert!(!extra_copies[0].exists());
    assert!(extra_copies[1].is_file());
    assert!(extra_copies[2].is_file());

    // Even a budget of 0 makes progress on the first pair/download.
    let nothing = droppedneedle_acquire::test_support::with_leftover_read_budget(
        slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone()),
        0,
    );
    assert_eq!(
        nothing.sweep_leftovers(&handles[1..], &[], &[]).await,
        [LeftoverCheck::Done]
    );
    assert!(!extra_copies[1].exists());
    assert!(extra_copies[2].is_file());

    // A claiming attempt holding the name OR the materialized path leaves the
    // copy intact and marks the handle Skipped until the claim is gone.
    let other = SourceHandle {
        username: "peer-2".to_owned(),
        ..handles[2].clone()
    };
    assert_eq!(
        source
            .sweep_leftovers(&handles[2..], std::slice::from_ref(&other), &[])
            .await,
        [LeftoverCheck::Skipped]
    );
    assert!(extra_copies[2].is_file());
    assert_eq!(
        source
            .sweep_leftovers(&handles[2..], &[], std::slice::from_ref(&extra_copies[2]))
            .await,
        [LeftoverCheck::Skipped],
        "materialized path claimed by another attempt stays protected"
    );
    assert!(extra_copies[2].is_file());
    assert_eq!(
        source.sweep_leftovers(&handles[2..], &[], &[]).await,
        [LeftoverCheck::Done]
    );
    assert!(!extra_copies[2].exists());

    // Mid-handle budget stop: a single handle with 4 identical copies under an
    // 18-byte budget stops after each pair, unlinking that copy without marking
    // the handle Done until the final pass finishes it.
    let multi_copies: Vec<_> = (1..=4)
        .map(|n| write_old(&format!("04 Sour Times_63900000000000000{n}.flac")))
        .collect();
    let multi_handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![r"@@music\Dummy (1994)\04 Sour Times.flac".to_owned()],
        sizes: vec![9],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert_eq!(
        source
            .sweep_leftovers(std::slice::from_ref(&multi_handle), &[], &[])
            .await,
        [],
        "stops mid-handle after reaching read budget"
    );
    assert!(multi_copies[0].is_file() && !multi_copies[1].exists());
    assert!(multi_copies[2].is_file() && multi_copies[3].is_file());
    assert_eq!(
        source
            .sweep_leftovers(std::slice::from_ref(&multi_handle), &[], &[])
            .await,
        []
    );
    assert!(!multi_copies[2].exists() && multi_copies[3].is_file());
    assert_eq!(
        source
            .sweep_leftovers(std::slice::from_ref(&multi_handle), &[], &[])
            .await,
        [LeftoverCheck::Done]
    );
    assert!(multi_copies[0].is_file() && !multi_copies[3].exists());

    // Empty downloads mount (e.g. unmounted share): nothing is checked.
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).expect("empty mount");
    let unmounted = slskd_source_for(&mock, empty, journal.clone(), targets.clone());
    assert_eq!(
        unmounted
            .sweep_leftovers(std::slice::from_ref(&handles[0]), &[], &[])
            .await,
        [LeftoverCheck::Skipped]
    );

    // Duplicate handles sharing a file in a read-only folder must BOTH receive
    // Failed (lazy outcome cache), never [Failed, Done].
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dup_source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());
        let dup_extra = write_old("01 Mysterons_639000000000000009.flac");
        std::fs::set_permissions(&album, std::fs::Permissions::from_mode(0o555)).expect("ro");
        let writable = std::fs::File::create(album.join("probe")).is_ok();
        let dup_checks = dup_source
            .sweep_leftovers(&[handles[0].clone(), handles[0].clone()], &[], &[])
            .await;
        std::fs::set_permissions(&album, std::fs::Permissions::from_mode(0o755)).expect("rw");
        if !writable {
            assert_eq!(
                dup_checks,
                [LeftoverCheck::Failed, LeftoverCheck::Failed],
                "duplicate handle sharing a failed file must not be marked Done"
            );
            assert!(dup_extra.is_file());
        }
    }
}

/// A file a peer shares under a numbered name (`01 Track_639….flac`) and an
/// attempt kept for Retry import saved as such is held by that attempt: a
/// finished download that names the plain `01 Track.flac` does not read the
/// folder, so the copy that equals it does not go (#897).
#[tokio::test]
async fn the_leftover_sweep_leaves_a_file_a_held_attempt_saved_under_a_numbered_name() {
    use std::time::SystemTime;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-leftover-numbered-holder");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-numbered", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;
    let album = mount.join("Dummy (1994)");
    std::fs::create_dir_all(&album).expect("album folder");
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    let put = |name: &str| {
        let path = album.join(name);
        std::fs::write(&path, b"flac-data").expect("file");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(old))
            .expect("old");
        path
    };
    let plain = put("01 Mysterons.flac");
    let held_file = put("01 Mysterons_639000000000000001.flac");
    let finished = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![r"@@music\Dummy (1994)\01 Mysterons.flac".to_owned()],
        sizes: vec![9],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let kept = SourceHandle {
        username: "peer-2".to_owned(),
        filenames: vec![r"@@music\Dummy (1994)\01 Mysterons_639000000000000001.flac".to_owned()],
        sizes: vec![9],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());
    assert_eq!(
        source
            .sweep_leftovers(
                std::slice::from_ref(&finished),
                std::slice::from_ref(&kept),
                &[],
            )
            .await,
        [LeftoverCheck::Skipped]
    );
    assert!(plain.is_file());
    assert!(held_file.is_file(), "the file the held attempt saved stays");

    // Once nothing holds it, it is a copy like the others.
    assert_eq!(
        source
            .sweep_leftovers(std::slice::from_ref(&finished), &[], &[])
            .await,
        [LeftoverCheck::Done]
    );
    assert!(plain.is_file());
    assert!(!held_file.exists());
}

/// A download whose files were compared in one folder and that has another
/// folder that cannot be listed was read: it answers `Failed`, not
/// `Skipped`, or it would be read again every hour (#897).
#[cfg(unix)]
#[tokio::test]
async fn the_leftover_sweep_says_failed_when_a_second_folder_cannot_be_listed_after_a_compare() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::SystemTime;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-leftover-second-folder");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-second", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;
    let album = mount.join("Dummy (1994)");
    let peer_album = mount.join("peer").join("Dummy (1994)");
    std::fs::create_dir_all(&album).expect("album folder");
    std::fs::create_dir_all(&peer_album).expect("peer folder");
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    for n in 1..=2 {
        let path = album.join(format!("01 Mysterons_63900000000000000{n}.flac"));
        std::fs::write(&path, b"flac-data").expect("copy");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(old))
            .expect("old");
    }
    let handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![r"@@music\Dummy (1994)\01 Mysterons.flac".to_owned()],
        sizes: vec![9],
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets.clone());
    std::fs::set_permissions(&peer_album, std::fs::Permissions::from_mode(0o000)).expect("mode");
    let locked = std::fs::read_dir(&peer_album).is_err();
    let checks = source
        .sweep_leftovers(std::slice::from_ref(&handle), &[], &[])
        .await;
    std::fs::set_permissions(&peer_album, std::fs::Permissions::from_mode(0o755)).expect("mode");
    if !locked {
        // Running as root: the folder can be read whatever its mode says.
        return;
    }
    assert_eq!(checks, [LeftoverCheck::Failed]);
}

#[tokio::test]
async fn slskd_discard_removes_unread_numbered_copy_by_ended_at_and_preserves_plain_and_other_attempts()
 {
    use droppedneedle_acquire::downloads::AttemptState;

    const DOTNET_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
    // 2026-06-15T12:00:00.000Z
    const T1_MS: i64 = 1_781_524_800_000;
    const T1_ISO: &str = "2026-06-15T12:00:00.000Z";
    // 2026-06-15T11:59:40.000Z (20s before T1)
    const T_STALE_MS: i64 = T1_MS - 20_000;
    const T_STALE_ISO: &str = "2026-06-15T11:59:40.000Z";
    // 2026-06-15T12:00:10.000Z (10s after T1)
    const T2_MS: i64 = T1_MS + 10_000;
    const T2_ISO: &str = "2026-06-15T12:00:10.000Z";
    let ticks = |ms: i64| DOTNET_EPOCH_TICKS + ms * 10_000;

    let mock = MockSlskd::start().await.expect("mock starts");
    let dir = ScratchDir::new("slskd-discard-numbered");
    let mount = dir.join("downloads");
    let journal = journal_with_task("t-slskd-numbered", "Portishead", "Dummy").await;
    let targets = no_targets(&journal).await;
    let source = slskd_source_for(&mock, mount.clone(), journal.clone(), targets);

    let album = mount.join("Dummy (1994)");
    std::fs::create_dir_all(&album).expect("album dir");

    // 1. Unread attempt: removes own numbered copy matching endedAt, preserves plain + other attempt's copy.
    let r1 = r"@@music\Dummy (1994)\01 Mysterons.flac".to_owned();
    let p1_plain = album.join("01 Mysterons.flac");
    let p1_own = album.join(format!("01 Mysterons_{}.flac", ticks(T1_MS + 1_500)));
    let p1_other = album.join(format!("01 Mysterons_{}.flac", ticks(T1_MS + 30_000)));
    std::fs::write(&p1_plain, b"flac-data").expect("plain 1");
    std::fs::write(&p1_own, b"flac-data").expect("own 1");
    std::fs::write(&p1_other, b"flac-data").expect("other 1");
    mock.inject_transfer_ended(
        "peer1",
        &r1,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    let h1 = SourceHandle {
        username: "peer1".to_owned(),
        filenames: vec![r1.clone()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-unread".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&h1).await.expect("discard unread"));
    assert!(
        !p1_own.exists(),
        "unread numbered copy within ±5s is removed"
    );
    assert!(p1_plain.is_file(), "plain copy stays");
    assert!(p1_other.is_file(), "other attempt's numbered copy stays");

    // 2. Landing stored `[""]` (unlocated): removes own numbered copy, preserves plain,
    // and when no numbered copy exists, still never falls through to plain file.
    let r2a = r"@@music\Dummy (1994)\02a Sour Times.flac".to_owned();
    let r2b = r"@@music\Dummy (1994)\02b Unlocated.flac".to_owned();
    let p2a_plain = album.join("02a Sour Times.flac");
    let p2a_own = album.join(format!("02a Sour Times_{}.flac", ticks(T1_MS)));
    let p2b_plain = album.join("02b Unlocated.flac");
    std::fs::write(&p2a_plain, b"flac-data").expect("plain 2a");
    std::fs::write(&p2a_own, b"flac-data").expect("own 2a");
    std::fs::write(&p2b_plain, b"flac-data").expect("plain 2b");
    mock.inject_transfer_ended(
        "peer2",
        &r2a,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    mock.inject_transfer_ended(
        "peer2",
        &r2b,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    let h2 = SourceHandle {
        username: "peer2".to_owned(),
        filenames: vec![r2a.clone(), r2b.clone()],
        sizes: vec![9, 9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-empty-paths".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let h2_json = serde_json::to_string(&h2).expect("encode h2");
    journal
        .run("test.seed_h2", move |store| {
            store.insert_attempt(
                "a-h2",
                "t-slskd-numbered",
                "soulseek",
                0,
                "slskd-empty-paths",
                &h2_json,
                AttemptState::CleanupPending,
                1.0,
            )?;
            store.store_paths(
                &SourceTag::Soulseek,
                "slskd-empty-paths",
                &[PathBuf::new(), PathBuf::new()],
                1.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed h2");
    assert!(
        source
            .discard(&h2)
            .await
            .expect("discard empty stored paths")
    );
    assert!(
        !p2a_own.exists(),
        "numbered copy for \"\" stored path is removed"
    );
    assert!(p2a_plain.is_file(), "plain 2a stays");
    assert!(
        p2b_plain.is_file(),
        "read.is_some() with \"\" must never fall through to plain locate_for_removal"
    );

    // 3. Partial stored paths `["/path/03a.flac", ""]`: removes stored path AND unlocated numbered copy.
    let r3a = r"@@music\Dummy (1994)\03a Strangers.flac".to_owned();
    let r3b = r"@@music\Dummy (1994)\03b It Could Be Sweet.flac".to_owned();
    let p3a_stored = album.join(format!("03a Strangers_{}.flac", ticks(T_STALE_MS)));
    let p3b_plain = album.join("03b It Could Be Sweet.flac");
    let p3b_own = album.join(format!("03b It Could Be Sweet_{}.flac", ticks(T1_MS)));
    std::fs::write(&p3a_stored, b"flac-data").expect("3a stored");
    std::fs::write(&p3b_plain, b"flac-data").expect("3b plain");
    std::fs::write(&p3b_own, b"flac-data").expect("3b own");
    mock.inject_transfer_ended(
        "peer3",
        &r3a,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    mock.inject_transfer_ended(
        "peer3",
        &r3b,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    let h3 = SourceHandle {
        username: "peer3".to_owned(),
        filenames: vec![r3a.clone(), r3b.clone()],
        sizes: vec![9, 9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-partial-paths".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let h3_json = serde_json::to_string(&h3).expect("encode h3");
    let p3a_for_store = p3a_stored.clone();
    journal
        .run("test.seed_h3", move |store| {
            store.insert_attempt(
                "a-h3",
                "t-slskd-numbered",
                "soulseek",
                1,
                "slskd-partial-paths",
                &h3_json,
                AttemptState::CleanupPending,
                2.0,
            )?;
            store.store_paths(
                &SourceTag::Soulseek,
                "slskd-partial-paths",
                &[p3a_for_store, PathBuf::new()],
                2.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed h3");
    assert!(
        source
            .discard(&h3)
            .await
            .expect("discard partial stored paths")
    );
    assert!(!p3a_stored.exists(), "stored path 3a is removed");
    assert!(!p3b_own.exists(), "unlocated numbered copy 3b is removed");
    assert!(p3b_plain.is_file(), "plain 3b stays");

    // 4. Ambiguity on disk (2 numbered copies within ±5s) fails closed without falling through to plain file.
    let r4 = r"@@music\Dummy (1994)\04 Wandering Star.flac".to_owned();
    let p4_plain = album.join("04 Wandering Star.flac");
    let p4_c1 = album.join(format!("04 Wandering Star_{}.flac", ticks(T1_MS + 1_000)));
    let p4_c2 = album.join(format!("04 Wandering Star_{}.flac", ticks(T1_MS + 2_000)));
    std::fs::write(&p4_plain, b"flac-data").expect("plain 4");
    std::fs::write(&p4_c1, b"flac-data").expect("c1 4");
    std::fs::write(&p4_c2, b"flac-data").expect("c2 4");
    mock.inject_transfer_ended(
        "peer4",
        &r4,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    let h4 = SourceHandle {
        username: "peer4".to_owned(),
        filenames: vec![r4.clone()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-ambig".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&h4).await.expect("discard ambig"));
    assert!(
        p4_plain.is_file(),
        "ambiguous numbered copy must never fall through to plain"
    );
    assert!(p4_c1.is_file(), "ambiguous copy 1 stays");
    assert!(p4_c2.is_file(), "ambiguous copy 2 stays");

    // 5. Stale pre-enqueue Completed, Succeeded record fails closed (neither numbered nor plain removed).
    let r5 = r"@@music\Dummy (1994)\05 It's a Fire.flac".to_owned();
    let p5_plain = album.join("05 It's a Fire.flac");
    let p5_stale = album.join(format!("05 It's a Fire_{}.flac", ticks(T_STALE_MS)));
    std::fs::write(&p5_plain, b"flac-data").expect("plain 5");
    std::fs::write(&p5_stale, b"flac-data").expect("stale 5");
    mock.inject_transfer_ended(
        "peer5",
        &r5,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T_STALE_ISO),
    );
    let h5 = SourceHandle {
        username: "peer5".to_owned(),
        filenames: vec![r5.clone()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS),
        job_name: "slskd-stale".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&h5).await.expect("discard stale"));
    assert!(
        p5_plain.is_file(),
        "stale pre-enqueue record must not remove plain"
    );
    assert!(
        p5_stale.is_file(),
        "stale pre-enqueue record must not remove numbered copy"
    );

    // 6. Two distinct in-window Completed, Succeeded records for the same file fail closed.
    let r6 = r"@@music\Dummy (1994)\06 Numb.flac".to_owned();
    let p6_plain = album.join("06 Numb.flac");
    let p6_c1 = album.join(format!("06 Numb_{}.flac", ticks(T1_MS)));
    let p6_c2 = album.join(format!("06 Numb_{}.flac", ticks(T2_MS)));
    std::fs::write(&p6_plain, b"flac-data").expect("plain 6");
    std::fs::write(&p6_c1, b"flac-data").expect("c1 6");
    std::fs::write(&p6_c2, b"flac-data").expect("c2 6");
    mock.inject_transfer_ended(
        "peer6",
        &r6,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    mock.inject_transfer_ended(
        "peer6",
        &r6,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T2_ISO),
    );
    let h6 = SourceHandle {
        username: "peer6".to_owned(),
        filenames: vec![r6.clone()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-two-records".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&h6).await.expect("discard two records"));
    assert!(p6_plain.is_file(), "2-record collision preserves plain");
    assert!(p6_c1.is_file(), "2-record collision preserves copy 1");
    assert!(p6_c2.is_file(), "2-record collision preserves copy 2");

    // 7. Missing endedAt fails closed for numbered copy.
    let r7 = r"@@music\Dummy (1994)\07 Roads.flac".to_owned();
    let p7_num = album.join(format!("07 Roads_{}.flac", ticks(T1_MS)));
    std::fs::write(&p7_num, b"flac-data").expect("num 7");
    mock.inject_transfer_ended("peer7", &r7, 9, 9, "Completed, Succeeded", None, None, None);
    let h7 = SourceHandle {
        username: "peer7".to_owned(),
        filenames: vec![r7.clone()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-no-ended".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    assert!(source.discard(&h7).await.expect("discard no endedAt"));
    assert!(
        p7_num.is_file(),
        "missing endedAt must not remove numbered copy"
    );

    // 8. Active/preserved sibling protection still blocks numbered copy deletion even when read has `""`.
    let r8 = r"@@music\Dummy (1994)\08 Pedestal.flac".to_owned();
    let p8_num = album.join(format!("08 Pedestal_{}.flac", ticks(T1_MS)));
    std::fs::write(&p8_num, b"flac-data").expect("num 8");
    mock.inject_transfer_ended(
        "peer8",
        &r8,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T1_ISO),
    );
    let h8 = SourceHandle {
        username: "peer8".to_owned(),
        filenames: vec![r8.clone()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS - 10_000),
        job_name: "slskd-sib-owner".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let h8_sib = SourceHandle {
        username: "peer8-other".to_owned(),
        filenames: vec![r"FLAC\Dummy (1994)\08 Pedestal.flac".to_owned()],
        sizes: vec![9],
        enqueued_at_ms: Some(T1_MS),
        job_name: "slskd-sib-active".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let (h8_json, h8_sib_json) = (
        serde_json::to_string(&h8).expect("encode h8"),
        serde_json::to_string(&h8_sib).expect("encode sib"),
    );
    journal
        .run("test.seed_h8", move |store| {
            store.insert_attempt(
                "a-h8",
                "t-slskd-numbered",
                "soulseek",
                2,
                "slskd-sib-owner",
                &h8_json,
                AttemptState::CleanupPending,
                3.0,
            )?;
            store.store_paths(
                &SourceTag::Soulseek,
                "slskd-sib-owner",
                &[PathBuf::new()],
                3.0,
            )?;
            store.insert_attempt(
                "a-h8-sib",
                "t-slskd-numbered",
                "soulseek",
                3,
                "slskd-sib-active",
                &h8_sib_json,
                AttemptState::InUse,
                4.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed h8 + sibling");
    assert!(source.discard(&h8).await.expect("discard with sibling"));
    assert!(
        p8_num.is_file(),
        "active sibling must protect numbered copy even when stored paths had \"\""
    );
}
