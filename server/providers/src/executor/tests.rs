//! Unit tests for the provider HTTP executor wire.

#[cfg(test)]
mod wire {
    use super::super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    const CAP: usize = 64 * 1024;

    /// Answer one request with `head` and then `body_bytes` of filler.
    async fn serve_once(head: &'static str, body_bytes: usize) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0, "client closed before sending headers");
                raw.extend_from_slice(&chunk[..read]);
            }
            // The client hangs up once it has seen too much, so a failed
            // write here is the refusal working.
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&vec![b' '; body_bytes]).await;
        });
        Url::parse(&format!("http://{address}/cover")).unwrap()
    }

    async fn send_with_policy(
        wire: &ReqwestWire,
        url: &Url,
        peer_policy: PeerPolicy,
    ) -> Result<WireAnswer, WireError> {
        let request = Request::get(url, &[], &[])
            .unwrap()
            .peer_policy(peer_policy);
        wire.send(Prepared {
            provider: "test",
            request: &request,
            url,
            max_body: CAP,
            peer_policy,
        })
        .await
    }

    async fn send(wire: &ReqwestWire, url: &Url) -> Result<WireAnswer, WireError> {
        send_with_policy(wire, url, PeerPolicy::Any).await
    }

    /// The real wire never buffers a body past its cap: a declared length
    /// over the cap and a body that streams past it are both refused.
    #[tokio::test]
    async fn a_body_over_the_cap_is_never_buffered_whole() {
        let wire = ReqwestWire::new(&HttpClientFactory::new().unwrap());

        let declared = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 65537\r\n\r\n", 0).await;
        assert!(matches!(
            send(&wire, &declared).await,
            Err(WireError::TooLarge)
        ));

        let streamed = serve_once("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n", CAP + 4096).await;
        assert!(matches!(
            send(&wire, &streamed).await,
            Err(WireError::TooLarge)
        ));
    }

    /// `ReqwestWire` enforces `PeerPolicy` pre-connect literals and DNS/peer
    /// filtering across `PublicOnly`, `SafeLan`, and `LanOnly`.
    #[tokio::test]
    async fn peer_policy_refuses_disallowed_targets_and_allows_loopback_for_lan_policies() {
        let wire = ReqwestWire::new(&HttpClientFactory::new().unwrap());

        for blocked in [
            "http://169.254.169.254/latest",
            "https://169.254.169.254/latest",
            "http://100.100.100.200/latest",
            "https://[fd00:ec2::254]/latest",
            "http://[fe80::1]/",
        ] {
            let url = Url::parse(blocked).unwrap();
            for policy in [
                PeerPolicy::Any,
                PeerPolicy::PublicOnly,
                PeerPolicy::SafeLan,
                PeerPolicy::LanOnly,
            ] {
                assert!(
                    matches!(
                        send_with_policy(&wire, &url, policy).await,
                        Err(WireError::Refused(_))
                    ),
                    "{blocked} under {policy:?} must be refused pre-connect"
                );
            }
        }

        // LanOnly refuses public IP literals before opening any socket.
        for public in ["http://8.8.8.8/token", "http://[2001:4860::8888]/token"] {
            let url = Url::parse(public).unwrap();
            assert!(
                matches!(
                    send_with_policy(&wire, &url, PeerPolicy::LanOnly).await,
                    Err(WireError::Refused(_))
                ),
                "{public} must be refused under LanOnly"
            );
        }

        // SafeLan and LanOnly both reach loopback cleanly; PublicOnly refuses loopback.
        for policy in [PeerPolicy::SafeLan, PeerPolicy::LanOnly] {
            let ok_url = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n", 2).await;
            let answer = send_with_policy(&wire, &ok_url, policy)
                .await
                .unwrap_or_else(|e| panic!("loopback under {policy:?} failed: {e:?}"));
            assert_eq!(answer.status, 200);
        }

        let loopback_url = Url::parse("http://127.0.0.1:9/").unwrap();
        assert!(matches!(
            send_with_policy(&wire, &loopback_url, PeerPolicy::PublicOnly).await,
            Err(WireError::Refused(_))
        ));
    }
}
