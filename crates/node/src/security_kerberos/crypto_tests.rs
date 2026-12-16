// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn n_fold_matches_rfc_3961() {
    for (input, bits, want) in [
        ("012345", 64, "be072631276b1955"),
        ("password", 56, "78a07b6caf85fa"),
        ("Rough Consensus, and Running Code", 64, "bb6ed30870b7f0e0"),
        (
            "password",
            168,
            "59e4a8ca7c0385c3c37b3f6d2000247cb6e6bd5b3e",
        ),
        (
            "MASSACHVSETTS INSTITVTE OF TECHNOLOGY",
            192,
            "db3b0d8f0b061e603282b308a50841229ad798fab9540c1b",
        ),
        ("Q", 168, "518a54a215a8452a518a54a215a8452a518a54a215"),
        ("ba", 168, "fb25d531ae8974499f52fd92ea9857c4ba24cf297e"),
        ("kerberos", 64, "6b65726265726f73"),
        ("kerberos", 128, "6b65726265726f737b9b5b2b93132b93"),
    ] {
        let mut out = vec![0u8; bits / 8];
        n_fold(input.as_bytes(), &mut out);
        assert_eq!(out, hex(want), "{input} {bits}");
    }
}

#[test]
fn cts_matches_rfc_3962() {
    let aes = Aes::new(&hex("636869636b656e207465726979616b69")).expect("key");
    for (plain, want) in [
        (
            "4920776f756c64206c696b652074686520",
            "c6353568f2bf8cb4d8a580362da7ff7f97",
        ),
        (
            "4920776f756c64206c696b65207468652047656e6572616c20476175277320",
            "fc00783e0efdb2c1d445d4c8eff7ed2297687268d6ecccc0c07b25e25ecfe5",
        ),
        (
            "4920776f756c64206c696b65207468652047656e6572616c2047617527732043",
            "39312523a78662d5be7fcbcc98ebf5a897687268d6ecccc0c07b25e25ecfe584",
        ),
    ] {
        let mut data = hex(plain);
        cts_encrypt(&aes, &mut data).expect("encrypts");
        assert_eq!(data, hex(want), "{plain}");
        cts_decrypt(&aes, &mut data).expect("decrypts");
        assert_eq!(data, hex(plain));
    }
}

#[test]
fn what_is_encrypted_decrypts_and_any_change_is_refused() {
    for (etype, key) in [(AES128, vec![7u8; 16]), (AES256, vec![9u8; 32])] {
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 100] {
            let plain: Vec<u8> = (0..len)
                .map(|i| u8::try_from(i % 251).expect("byte"))
                .collect();
            let sealed = encrypt(etype, &key, 2, [3; 16], &plain).expect("seals");
            assert_eq!(sealed.len(), len + 28);
            assert_eq!(decrypt(etype, &key, 2, &sealed), Some(plain.clone()));
            assert_eq!(decrypt(etype, &key, 11, &sealed), None, "another usage");
            for at in [0, sealed.len() / 2, sealed.len() - 1] {
                let mut bad = sealed.clone();
                bad[at] ^= 1;
                assert_eq!(decrypt(etype, &key, 2, &bad), None, "{len} {at}");
            }
            let mut other = key.clone();
            other[0] ^= 1;
            assert_eq!(decrypt(etype, &other, 2, &sealed), None);
        }
    }
    assert_eq!(decrypt(23, &[0; 16], 2, &[0; 64]), None, "rc4 is not taken");
    assert_eq!(
        decrypt(AES128, &[0; 32], 2, &[0; 64]),
        None,
        "wrong key length"
    );
    assert_eq!(decrypt(AES128, &[0; 16], 2, &[0; 27]), None, "too short");
}
