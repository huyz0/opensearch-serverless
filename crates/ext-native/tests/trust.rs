//! Trust before any load (docs/specs/plugin-system, slice 5): a library is
//! judged by its SHA-256 alone, and what is loaded is the verified bytes.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use oss_ext_native::private::{CopyError, PrivateCopy};
use oss_ext_native::trust::{
    MAX_LIBRARY_BYTES, TrustError, hash_hex, hash_reader, read_library, read_library_within,
    verified_hash, verified_hash_within,
};

fn scratch(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "oss-ext-native-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn the_hash_is_the_lowercase_sha256_hex() {
    assert_eq!(
        hash_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hash_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn only_a_library_on_the_allow_list_is_trusted() {
    let hash = hash_hex(b"library");
    let other = hash_hex(b"another");
    assert_eq!(
        verified_hash(b"library", &[other.clone(), hash.clone()]),
        Ok(hash.clone())
    );
    assert_eq!(
        verified_hash(b"library", std::slice::from_ref(&other)),
        Err(TrustError::NotAllowed(hash.clone()))
    );
    assert_eq!(
        verified_hash(b"library", &[]),
        Err(TrustError::NotAllowed(hash.clone()))
    );
    // A digest in capitals is not the digest: the policy parser refuses it,
    // and this does not accept it either.
    assert!(verified_hash(b"library", &[hash.to_uppercase()]).is_err());
    assert!(
        TrustError::NotAllowed(hash.clone())
            .to_string()
            .contains(&hash)
    );
}

#[test]
fn a_library_of_exactly_the_ceiling_is_hashed_and_one_byte_more_is_not() {
    assert_eq!(MAX_LIBRARY_BYTES, 128 * 1024 * 1024);
    let at = vec![7_u8; 64];
    let hash = hash_hex(&at);
    assert_eq!(
        verified_hash_within(&at, std::slice::from_ref(&hash), 64),
        Ok(hash.clone())
    );
    assert_eq!(
        verified_hash_within(&at, &[hash], 63),
        Err(TrustError::TooLarge)
    );
    assert!(TrustError::TooLarge.to_string().contains("larger than"));
}

#[cfg(unix)]
#[test]
fn the_private_copy_is_closed_to_others_and_read_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("modes");
    let hash = hash_hex(b"verified");
    let copy = PrivateCopy::write(&dir, &hash, b"verified").expect("written");
    let mode =
        |p: &std::path::Path| fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(copy.path()), 0o500);
    assert_eq!(copy.hash(), hash);
    assert_eq!(copy.path(), dir.join(format!("{hash}.lib")));
    assert_eq!(
        hash_reader(fs::File::open(copy.path()).expect("open")).expect("read"),
        hash
    );
    copy.verify().expect("still what was verified");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_directory_open_to_others_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("open");
    fs::create_dir_all(&dir).expect("dir");
    for bad in [0o755, 0o770, 0o707, 0o701] {
        fs::set_permissions(&dir, fs::Permissions::from_mode(bad)).expect("chmod");
        let hash = hash_hex(b"x");
        let e = PrivateCopy::write(&dir, &hash, b"x").expect_err("refused");
        assert!(matches!(e, CopyError::Open(_)), "{bad:o}");
        assert!(e.to_string().contains("accessible to other users"));
    }
    // A private one that already exists is fine.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    PrivateCopy::write(&dir, &hash_hex(b"x"), b"x").expect("private");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_copy_that_changed_is_not_the_library_that_was_verified() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("changed");
    let hash = hash_hex(b"verified");
    let copy = PrivateCopy::write(&dir, &hash, b"verified").expect("written");
    fs::set_permissions(copy.path(), fs::Permissions::from_mode(0o600)).expect("chmod");
    fs::write(copy.path(), b"tampered").expect("tamper");
    let e = copy.verify().expect_err("changed");
    assert!(matches!(e, CopyError::Changed(_)));
    assert!(e.to_string().contains("not the library that was verified"));
    // Writing again over a file that no longer matches is refused too.
    assert!(matches!(
        PrivateCopy::write(&dir, &hash, b"verified"),
        Err(CopyError::Changed(_))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_copy_already_there_that_still_matches_is_kept() {
    let dir = scratch("again");
    let hash = hash_hex(b"verified");
    PrivateCopy::write(&dir, &hash, b"verified").expect("first");
    PrivateCopy::write(&dir, &hash, b"verified").expect("second");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_stream_hashes_as_its_bytes_do_across_chunk_boundaries() {
    for n in [0_usize, 1, 65_535, 65_536, 65_537, 200_000] {
        let bytes = vec![9_u8; n];
        assert_eq!(
            hash_reader(bytes.as_slice()).expect("read"),
            hash_hex(&bytes),
            "{n}"
        );
    }
}

#[test]
fn a_library_file_is_read_whole_up_to_one_byte_past_the_ceiling() {
    let dir = scratch("read");
    fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("lib.so");
    fs::write(&path, b"0123456789").expect("write");
    assert_eq!(read_library(&path).expect("read"), b"0123456789");
    assert_eq!(read_library_within(&path, 10).expect("read"), b"0123456789");
    assert_eq!(read_library_within(&path, 4).expect("read"), b"01234");
    assert!(read_library(&dir.join("missing.so")).is_err());
    let _ = fs::remove_dir_all(&dir);
}

mod signed {
    use oss_ext_native::trust::{TrustError, hash_hex, verified_signature};
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn key() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    fn sign(k: &Ed25519KeyPair, id: &str, bytes: &[u8]) -> String {
        let msg = format!("oss-plugin-v1\0{id}\0{}", hash_hex(bytes));
        hex(k.sign(msg.as_bytes()).as_ref())
    }

    #[test]
    fn a_library_signed_for_its_id_by_the_named_key_is_trusted() {
        let k = key();
        let public = hex(k.public_key().as_ref());
        let sig = sign(&k, "ltr", b"library");
        assert_eq!(
            verified_signature(b"library", "ltr", &public, &sig),
            Ok(hash_hex(b"library"))
        );
    }

    #[test]
    fn another_key_other_bytes_another_id_or_a_malformed_value_is_refused() {
        let k = key();
        let public = hex(k.public_key().as_ref());
        let sig = sign(&k, "ltr", b"library");
        let other_public = hex(key().public_key().as_ref());
        for (bytes, id, pk, s) in [
            (&b"library"[..], "ltr", other_public.as_str(), sig.as_str()),
            (b"changed", "ltr", public.as_str(), sig.as_str()),
            (b"library", "other", public.as_str(), sig.as_str()),
            (b"library", "ltr", "zz", sig.as_str()),
            (b"library", "ltr", public.as_str(), "00"),
            (b"library", "ltr", &public[..62], sig.as_str()),
        ] {
            assert_eq!(
                verified_signature(bytes, id, pk, s),
                Err(TrustError::BadSignature),
                "{id} {pk} {s}"
            );
        }
    }

    #[test]
    fn a_library_over_the_ceiling_is_refused_before_it_is_hashed() {
        let big = vec![0u8; oss_ext_native::trust::MAX_LIBRARY_BYTES + 1];
        assert_eq!(
            verified_signature(&big, "ltr", "", ""),
            Err(TrustError::TooLarge)
        );
    }
}
