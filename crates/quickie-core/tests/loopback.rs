//! Full sender → receiver round trip over localhost TCP.

use std::time::Duration;

use quickie_core::*;
use tokio::sync::mpsc;

async fn start_receiver(
    dir: &std::path::Path,
    auto: bool,
) -> (
    u16,
    mpsc::UnboundedReceiver<ReceiveEvent>,
    CancellationToken,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let opts = ReceiverOptions {
        local: LocalDevice::new("Receiver"),
        download_dir: dir.to_path_buf(),
        port: 0,
    };
    tokio::spawn(run_receiver(opts, tx, cancel.clone()));
    let port = match rx.recv().await.unwrap() {
        ReceiveEvent::Listening { port } => port,
        e => panic!("unexpected {e:?}"),
    };
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let ReceiveEvent::Request(req) = &ev {
                if auto { req.accept() } else { req.reject() }
            }
            let _ = out_tx.send(ev);
        }
    });
    (port, out_rx, cancel)
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("quickie-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn files_roundtrip() {
    let src = tmpdir("src");
    let dst = tmpdir("dst");
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::create_dir_all(src.join("folder/sub")).unwrap();
    std::fs::write(src.join("folder/sub/note.txt"), b"hi").unwrap();
    std::fs::write(src.join("empty.txt"), b"").unwrap();

    let (port, mut events, cancel) = start_receiver(&dst, true).await;
    let mut seen = Vec::new();
    send_to(
        &LocalDevice::new("Sender"),
        ([127, 0, 0, 1], port).into(),
        Payload::Files(vec![
            src.join("big.bin"),
            src.join("folder"),
            src.join("empty.txt"),
        ]),
        CancellationToken::new(),
        |e| seen.push(e),
    )
    .await
    .expect("send ok");
    assert!(matches!(seen.last(), Some(SendEvent::Completed)));
    assert!(
        seen.iter()
            .any(|e| matches!(e, SendEvent::Connected { .. }))
    );

    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap() {
                ReceiveEvent::Completed { files, .. } => return files,
                ReceiveEvent::Failed { error, .. } => panic!("receiver failed: {error}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(completed.len(), 3);
    assert_eq!(std::fs::read(dst.join("big.bin")).unwrap(), big);
    assert_eq!(
        std::fs::read(dst.join("folder/sub/note.txt")).unwrap(),
        b"hi"
    );
    assert_eq!(std::fs::read(dst.join("empty.txt")).unwrap(), b"");
    cancel.cancel();
}

#[tokio::test]
async fn text_roundtrip() {
    let dst = tmpdir("text");
    let (port, mut events, cancel) = start_receiver(&dst, true).await;
    send_to(
        &LocalDevice::new("Sender"),
        ([127, 0, 0, 1], port).into(),
        Payload::Url("https://example.com/hello".into()),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .unwrap();
    loop {
        if let ReceiveEvent::Completed { text, .. } = events.recv().await.unwrap() {
            let t = text.unwrap();
            assert_eq!(t.kind, TextKind::Url);
            assert_eq!(t.content, "https://example.com/hello");
            break;
        }
    }
    cancel.cancel();
}

#[tokio::test]
async fn rejection_is_reported() {
    let dst = tmpdir("reject");
    let src = tmpdir("reject-src");
    std::fs::write(src.join("a.txt"), b"a").unwrap();
    let (port, _events, cancel) = start_receiver(&dst, false).await;
    let err = send_to(
        &LocalDevice::new("Sender"),
        ([127, 0, 0, 1], port).into(),
        Payload::Files(vec![src.join("a.txt")]),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, Error::Rejected(RejectReason::Declined)),
        "{err}"
    );
    assert!(!dst.join("a.txt").exists());
    cancel.cancel();
}
