use super::{
    CachedProbes, DownloadClientId, DownloadClientIssue, DownloadClientIssueKind, UsenetVerdict,
    all_sources_blocked, blocking_client_issues, client_problems,
};
use crate::downloads::source_tag::SourceTag;
use crate::imports::health::{ClientProbe, DeemixStatusResponse, DeemixWarning};
use crate::imports::mount::{MountCheck, MountReason, SlskdMountReport};

fn probe(enabled: bool, configured: bool, reachable: bool) -> ClientProbe {
    ClientProbe {
        enabled,
        configured,
        reachable,
        version: None,
        message: String::new(),
    }
}

fn usenet(enabled: bool, configured: bool, reachable: bool) -> UsenetVerdict {
    UsenetVerdict {
        status: probe(enabled, configured, reachable),
        ..UsenetVerdict::default()
    }
}

fn deemix(
    enabled: bool,
    configured: bool,
    reachable: bool,
    deezer_reachable: bool,
    signed_in: bool,
    warnings: Vec<DeemixWarning>,
) -> DeemixStatusResponse {
    DeemixStatusResponse {
        enabled,
        configured,
        reachable,
        deezer_reachable,
        signed_in,
        warnings,
        ..DeemixStatusResponse::default()
    }
}

fn mount(ok: bool) -> Option<SlskdMountReport> {
    Some(SlskdMountReport {
        mount: MountCheck {
            ok,
            move_supported: ok,
            reason: if ok {
                MountReason::Ok
            } else {
                MountReason::Missing
            },
            path: "/downloads".to_owned(),
        },
        advisory: None,
        client_downloads_dir: None,
        effective_path: "/downloads".to_owned(),
    })
}

#[test]
fn client_problems_and_all_sources_blocked() {
    let probes = CachedProbes {
        slskd: probe(true, false, false),
        slskd_mount: mount(false),
        sabnzbd: usenet(true, true, false),
        nzbget: usenet(false, true, false),
        deemix: deemix(true, true, true, true, false, Vec::new()),
    };
    let slskd_setup = DownloadClientIssue {
        client: DownloadClientId::Slskd,
        kind: DownloadClientIssueKind::NotSetUp,
    };
    let usenet_down = DownloadClientIssue {
        client: DownloadClientId::Sabnzbd,
        kind: DownloadClientIssueKind::Unreachable,
    };
    let deemix_signed_out = DownloadClientIssue {
        client: DownloadClientId::Deemix,
        kind: DownloadClientIssueKind::NotSignedIn,
    };
    assert_eq!(
        client_problems(&probes),
        vec![slskd_setup, usenet_down, deemix_signed_out]
    );
    assert_eq!(
        blocking_client_issues(&probes),
        vec![usenet_down, deemix_signed_out]
    );
    assert!(!all_sources_blocked(&probes, &[]));
    assert!(all_sources_blocked(
        &probes,
        &[SourceTag::Soulseek, SourceTag::Usenet, SourceTag::Deezer]
    ));
    assert!(!all_sources_blocked(
        &probes,
        &[SourceTag::Deezer, SourceTag::Plugin("fixed".to_owned())]
    ));

    let mut healthy = probes.clone();
    healthy.slskd = probe(true, true, true);
    healthy.slskd_mount = mount(true);
    healthy.sabnzbd = usenet(true, true, true);
    healthy.nzbget = usenet(true, true, true);
    healthy.deemix = deemix(true, true, true, true, true, Vec::new());
    assert!(client_problems(&healthy).is_empty());
    assert!(!all_sources_blocked(
        &healthy,
        &[SourceTag::Soulseek, SourceTag::Usenet, SourceTag::Deezer]
    ));

    // A client whose folder is unusable is blocking too; a Deemix that
    // cannot reach Deezer is unreachable before it is signed out.
    let mut folder = healthy.clone();
    folder.slskd_mount = mount(false);
    folder.deemix = deemix(
        true,
        true,
        true,
        true,
        true,
        vec![DeemixWarning::OverwriteOff, DeemixWarning::MountOverlaps],
    );
    assert_eq!(
        client_problems(&folder),
        vec![
            DownloadClientIssue {
                client: DownloadClientId::Slskd,
                kind: DownloadClientIssueKind::FolderUnusable,
            },
            DownloadClientIssue {
                client: DownloadClientId::Deemix,
                kind: DownloadClientIssueKind::FolderUnusable,
            },
        ]
    );
    assert!(all_sources_blocked(&folder, &[SourceTag::Soulseek]));
    assert!(all_sources_blocked(&folder, &[SourceTag::Deezer]));

    let unreachable = CachedProbes {
        deemix: deemix(true, true, false, false, false, Vec::new()),
        ..CachedProbes::default()
    };
    assert_eq!(
        client_problems(&unreachable),
        vec![DownloadClientIssue {
            client: DownloadClientId::Deemix,
            kind: DownloadClientIssueKind::Unreachable,
        }]
    );
    let deezer_down = CachedProbes {
        deemix: deemix(true, true, true, false, false, Vec::new()),
        ..CachedProbes::default()
    };
    assert_eq!(
        client_problems(&deezer_down),
        vec![DownloadClientIssue {
            client: DownloadClientId::Deemix,
            kind: DownloadClientIssueKind::Unreachable,
        }]
    );
    assert_eq!(
        DownloadClientId::as_str(DownloadClientId::Sabnzbd),
        "sabnzbd"
    );
    assert_eq!(DownloadClientId::as_str(DownloadClientId::Nzbget), "nzbget");
    assert!(DownloadClientIssueKind::NotSignedIn.is_blocking());
    assert!(!DownloadClientIssueKind::NotSetUp.is_blocking());
}
