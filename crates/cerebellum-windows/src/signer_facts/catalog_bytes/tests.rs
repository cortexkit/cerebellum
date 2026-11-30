use super::*;

#[test]
fn windows_catalog_subject_algorithm_keeps_sha1_explicit() {
    assert_eq!(
        algorithm_for(Some(CATALOG_LIST_MEMBER)).unwrap(),
        CatalogAlgorithm::Sha1
    );
    assert_eq!(
        algorithm_for(Some(CATALOG_LIST_MEMBER2)).unwrap(),
        CatalogAlgorithm::Sha256
    );
    assert!(algorithm_for(Some(CATALOG_LIST)).is_err());
    assert!(algorithm_for(None).is_err());
}

#[test]
fn windows_hybrid_catalog_refuses_short_reads_and_size_changes() {
    let short = read_once(
        4,
        |buffer, offset| {
            if offset == 0 {
                buffer[..2].copy_from_slice(b"ab");
                Ok(2)
            } else {
                Ok(0)
            }
        },
        || Ok(4),
    );
    assert!(
        short.is_err(),
        "short read accepted despite unchanged metadata"
    );

    let fill = |buffer: &mut [u8], offset| {
        assert_eq!(offset, 0);
        buffer.copy_from_slice(b"abcd");
        Ok(4)
    };
    assert_eq!(read_once(4, fill, || Ok(4)).unwrap(), b"abcd");
    assert!(
        read_once(4, fill, || Ok(5)).is_err(),
        "changed final size was accepted"
    );
}
