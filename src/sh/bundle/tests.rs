use super::*;
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "apollo-stream-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        #[cfg(windows)]
        crate::windows_storage::prepare(&path, true).unwrap();
        #[cfg(unix)]
        crate::service_file::directory(&path, true).unwrap();
        Self(path)
    }

    fn destination(&self) -> Download {
        let Transfer::Download(file) = Transfer::download(&self.0.join("dst")).unwrap() else {
            unreachable!()
        };
        file
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in ["src", "dst", "alias"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        std::fs::remove_dir(&self.0).unwrap();
    }
}

#[tokio::test]
async fn bundle_stream_round_trips_under_backpressure_at_chunk_boundaries() {
    for size in [1, 2, 3, RAW - 1, RAW, RAW + 1, RAW * 5 + 2] {
        let fixture = Fixture::new();
        let data = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        let source = fixture.0.join("src");
        std::fs::write(&source, &data).unwrap();
        let Transfer::Upload(upload) = Transfer::upload(&source).unwrap() else {
            unreachable!()
        };
        let trailer = format!("{}\n", upload.marker);
        let (mut writer, mut reader) = tokio::io::duplex(511);
        let send = async move {
            upload.send(&mut writer).await.unwrap();
            writer.shutdown().await.unwrap();
        };
        let read = async {
            let mut observed = Vec::new();
            reader.read_to_end(&mut observed).await.unwrap();
            observed
        };
        let ((), sent) = tokio::join!(send, read);
        let encoded = STANDARD.encode(&data);
        assert_eq!(sent, format!("{encoded}{trailer}").as_bytes());
        let frame = format!("AO1 {size:010}\n{encoded}");
        let (mut writer, reader) = tokio::io::duplex(511);
        let ((), result) = tokio::join!(
            async move {
                writer.write_all(frame.as_bytes()).await.unwrap();
                writer.shutdown().await.unwrap();
            },
            fixture.destination().store(reader, size as u64)
        );
        result.unwrap();
        assert_eq!(std::fs::read(fixture.0.join("dst")).unwrap(), data);
    }
}

#[tokio::test]
async fn bundle_frame_rejects_partial_oversized_ambiguous_or_corrupt_data() {
    assert!(check_size(MAX_BYTES, MAX_BYTES).is_ok());
    assert!(check_size(MAX_BYTES + 1, MAX_BYTES).is_err());
    for (input, consumed) in [
        ("", 0),
        ("AO1 0000", 8),
        ("AO1 0000000000\n", 15),
        ("AO1 0000000005\nYWJjZA==", 15),
        ("AO1 9999999999\nMORE", 15),
        ("AO1 +000000001\nYQ==", 15),
        ("AO1 0000000001 YQ==", 15),
        ("AO2 0000000001\nYQ==", 15),
        ("AO1 0000000001\nYQ=", 18),
        ("AO1 0000000001\nYQ==\nMORE", 20),
        ("AO1 0000000001\nYQ==Zg==", 20),
        ("AO1 0000000001\nY!==", 19),
        ("AO1 0000000001\nYR==", 19),
        ("AO1 0000000001\nYWJj", 19),
        ("AO1 0000000003\nYQ==", 19),
        ("AO1 0000000004\nYQ==YQ==", 23),
        ("AO1 0000000004\nYWJj", 19),
    ] {
        let fixture = Fixture::new();
        let mut reader = std::io::Cursor::new(input.as_bytes());
        assert!(
            fixture.destination().store(&mut reader, 4).await.is_err(),
            "{input}"
        );
        assert_eq!(reader.position(), consumed, "{input}");
    }
}

#[tokio::test]
async fn bundle_spool_rejects_alias_reuse_mutation_and_storage_failure() {
    let fixture = Fixture::new();
    let path = fixture.0.join("src");
    let alias = fixture.0.join("alias");
    std::fs::write(&path, []).unwrap();
    assert!(Transfer::upload(&path).is_err());
    std::fs::write(&path, b"preserve").unwrap();
    assert!(Transfer::download(&path).is_err());
    std::fs::hard_link(&path, &alias).unwrap();
    assert!(Transfer::upload(&alias).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"preserve");
    std::fs::remove_file(&alias).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert!(Transfer::upload(&alias).is_err());
        assert!(Transfer::download(&alias).is_err());
    }
    for replacement in ["longer value", "short"] {
        std::fs::write(&path, b"preserve").unwrap();
        let Transfer::Upload(upload) = Transfer::upload(&path).unwrap() else {
            unreachable!()
        };
        std::fs::write(&path, replacement).unwrap();
        let mut sent = Vec::new();
        assert!(upload.send(&mut sent).await.is_err());
        assert!(!sent.contains(&b'\n'));
    }
    let readonly = Download(File::open(&path).await.unwrap());
    assert!(readonly
        .receive(b"AO1 0000000001\nYQ==".as_slice())
        .await
        .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"short");
}
