//! Which releases are offered, from a server on this computer that can lie.

use std::io::Write as _;

use zoi_core::pgp::{SignatureCheck, builtin_cert, check_detached};
use zoi_media::own_file::{Verdict, examine};
use zoi_media::release::{Offers, ReleaseId};
use zoi_media::seen::Seen;
use zoi_media::testing::{Page, Publisher, Signer};
use zoi_media::web::{Answer, Web};
use zoi_media::{Error, Fallback, SignedBy, Trust, distributions};

/// Two editions for PCs.
fn images() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    vec![
        ("plasma", "amd64", b"plasma".to_vec()),
        ("minimal", "amd64", b"minimal".to_vec()),
    ]
}

/// The names of the best release and of the others.
fn names(offers: &Offers) -> (String, Vec<String>) {
    (
        offers.best.id.to_string(),
        offers.others.iter().map(|r| r.id.to_string()).collect()
    )
}

#[test]
fn the_newest_stable_release_comes_first() {
    let publisher = Publisher::new();
    assert_eq!(publisher.source().offers(), Err(Error::NothingOffered));
    publisher.release("2027.01.15", "beta", &images());
    publisher.release("2027.02.01", "beta", &images());
    // While there is no stable release, the newest beta.
    let offers = publisher.source().offers().expect("offers");
    assert_eq!(
        names(&offers),
        ("2027.02.01".to_string(), vec!["2027.01.15".to_string()])
    );
    assert_eq!(offers.best.signed_by, SignedBy::PostQuantum);
    assert_eq!(offers.best.version, "1.0 Beta");
    assert_eq!(offers.best.date, Some(jiff::civil::date(2027, 2, 1)));
    // The image of an unknown type is left out.
    assert_eq!(offers.best.images.len(), 2);
    let image = offers.best.image("plasma", "amd64").expect("the image");
    assert_eq!(image.size, Some(6));
    assert_eq!(image.min_drive, 8_000_000);

    publisher.release("2027.02.01.1", "stable", &images());
    publisher.release("2027.03.01", "beta", &images());
    // One without a manifest is not offered, nor one of another channel.
    publisher.signed("2027.03.02", "SHA512SUMS", b"");
    publisher.release("2027.03.03", "nightly", &images());
    let offers = publisher.source().offers().expect("offers");
    assert_eq!(
        names(&offers),
        (
            "2027.02.01.1".to_string(),
            vec![
                "2027.03.01".to_string(),
                "2027.02.01".to_string(),
                "2027.01.15".to_string()
            ]
        )
    );
}

#[test]
fn a_wrong_signature_always_stops() {
    let id = "2027.01.15";
    let manifest =
        |suffix: &str| Publisher::path(id, &format!("release.json{suffix}"));
    let publisher = Publisher::new();
    // An older good release does not hide it.
    publisher.release("2027.01.01", "beta", &images());
    publisher.release(id, "beta", &images());
    let text = br#"{"schema": 1}"#;
    for (path, page) in [
        // The file was changed.
        (manifest(""), Page::new(&text[..])),
        // Another key, junk, a web page, an empty file, and a classical
        // signature in the place of the post-quantum one.
        (
            manifest(".sig.pq"),
            Page::new(Signer::post_quantum().sign(text))
        ),
        (manifest(".sig.pq"), Page::new("junk")),
        (manifest(".sig.pq"), Page::new("<html>Sign in</html>")),
        (manifest(".sig.pq"), Page::new("")),
        (manifest(".sig.pq"), Page::new(publisher.pgp.sign(text)))
    ] {
        publisher.release(id, "beta", &images());
        publisher.server.put(&path, page);
        assert!(
            matches!(
                publisher.source().offers(),
                Err(Error::WrongSignature { .. })
            ),
            "{path}"
        );
    }
}

#[test]
fn a_classical_key_makes_no_post_quantum_signature() {
    // Even if the key for them could sign the old way as well.
    let mut publisher = Publisher::new();
    publisher.post_quantum = Signer::classical();
    publisher.release("2027.01.15", "beta", &images());
    assert!(matches!(
        publisher.source().offers(),
        Err(Error::WrongSignature { .. })
    ));
}

#[test]
fn the_classical_signature_does_when_the_other_is_missing() {
    let id = "2027.01.15";
    let publisher = Publisher::new();
    publisher.release(id, "beta", &images());
    let pq = Publisher::path(id, "release.json.sig.pq");
    let asc = Publisher::path(id, "release.json.asc");
    publisher.server.remove(&pq);
    let offers = publisher.source().offers().expect("offers");
    assert_eq!(
        offers.best.signed_by,
        SignedBy::Pgp(Some(Fallback::Missing))
    );

    // Trouble with the server is not a missing signature.
    for status in [500, 503, 403] {
        publisher.server.put(&pq, Page::status(status));
        assert!(
            matches!(
                publisher.source().offers(),
                Err(Error::Unreachable { .. })
            ),
            "{status}"
        );
    }

    // Then the classical one must be good.
    publisher.server.remove(&pq);
    publisher
        .server
        .put(&asc, Page::new(Signer::classical().sign(b"x")));
    assert!(matches!(
        publisher.source().offers(),
        Err(Error::WrongSignature { .. })
    ));
    publisher.server.remove(&asc);
    assert!(matches!(
        publisher.source().offers(),
        Err(Error::WrongSignature { .. })
    ));
}

#[test]
fn an_old_release_does_not_pass_for_a_new_one() {
    let publisher = Publisher::new();
    publisher.release("2027.01.15", "beta", &images());
    publisher.release("2027.02.01", "beta", &images());
    // The server hands out the old manifest, with its good signatures, as
    // the new release.
    let old = Publisher::new();
    let old_text = {
        old.release("2027.01.15", "beta", &images());
        br#"{"schema":1,"id":"parlex","name":"","version":"1","release":"2027.01.15","date":"2027-01-15","channel":"beta","images":[]}"#
    };
    publisher.signed("2027.02.01", "release.json", old_text);
    assert!(matches!(
        publisher.source().offers(),
        Err(Error::WrongContent { .. })
    ));
    // Nor another distribution's.
    let other = String::from_utf8_lossy(old_text)
        .replace("\"parlex\"", "\"other\"")
        .replace("2027.01.15", "2027.02.01");
    publisher.signed("2027.02.01", "release.json", other.as_bytes());
    assert!(matches!(
        publisher.source().offers(),
        Err(Error::WrongContent { .. })
    ));
}

#[test]
fn nothing_before_the_oldest_is_offered() {
    let publisher = Publisher::new();
    publisher.release("2026.12.20", "stable", &images());
    assert_eq!(publisher.source().offers(), Err(Error::NothingOffered));
}

#[test]
fn a_server_that_goes_back_is_noticed() {
    let dir = tempfile::tempdir().expect("a folder");
    let path = dir.path().join("new/seen.json");
    let publisher = Publisher::new();
    publisher.release("2027.01.15", "stable", &images());
    let old = publisher.source().offers().expect("offers");
    publisher.release("2027.02.01", "stable", &images());
    let new = publisher.source().offers().expect("offers");

    let mut seen = Seen::load(path.clone());
    assert_eq!(seen.newer_than("parlex", &old), None);
    seen.remember("parlex", &new, false).expect("kept");
    let mut seen = Seen::load(path.clone());
    assert_eq!(
        seen.newer_than("parlex", &old),
        ReleaseId::parse("2027.02.01")
    );
    assert_eq!(seen.newer_than("parlex", &new), None);
    assert_eq!(seen.newer_than("other", &old), None);
    // Looking again does not make it forget; the user's word does.
    seen.remember("parlex", &old, false).expect("kept");
    assert!(seen.newer_than("parlex", &old).is_some());
    seen.remember("parlex", &old, true).expect("kept");
    assert_eq!(Seen::load(path).newer_than("parlex", &old), None);
}

#[test]
fn a_distribution_without_manifests_goes_by_the_names() {
    let mut publisher = Publisher::new();
    publisher.distribution.release.manifest = None;
    publisher.release(
        "2027.01.15",
        "beta",
        &[
            ("plasma", "amd64", b"plasma".to_vec()),
            ("plasma", "riscv64", b"plasma".to_vec())
        ]
    );
    let offers = publisher.source().offers().expect("offers");
    let [image] = offers.best.images.as_slice() else {
        panic!("{:?}", offers.best.images);
    };
    assert_eq!((image.profile.as_str(), image.size), ("plasma", None));
    // An old list with good signatures has other names in it.
    publisher.signed(
        "2027.01.15",
        "SHA512SUMS",
        format!("{}  parlex-plasma-2027.01.01-amd64.iso\n", "a".repeat(128))
            .as_bytes()
    );
    assert!(matches!(
        publisher.source().offers(),
        Err(Error::WrongContent { .. })
    ));
}

#[test]
fn only_https_is_used() {
    let publisher = Publisher::new();
    publisher.release("2027.01.15", "beta", &images());
    let url = format!("{}/2027.01.15/SHA512SUMS", publisher.server.url);
    assert!(matches!(
        Web::insecure().expect("a client").fetch(&url, 10_000),
        Ok(Answer::Found(_))
    ));
    let before = publisher.server.asked().len();
    assert!(Web::new().expect("a client").fetch(&url, 10_000).is_err());
    assert_eq!(publisher.server.asked().len(), before, "it was asked");
}

/// Writes `data` into a file called `name` and examines it.
fn examined(
    publisher: &Publisher,
    name: &str,
    data: &[u8]
) -> Result<Verdict, Error> {
    let dir = tempfile::tempdir().expect("a folder");
    let path = dir.path().join(name);
    std::fs::File::create(&path)
        .and_then(|mut file| file.write_all(data))
        .expect("the file");
    examine(&[publisher.source()], &path, &zoi_media::job::Job::new())
        .map(|file| file.verdict)
}

/// The start of an ISO called `label`.
fn iso(label: &str) -> Vec<u8> {
    let mut iso = vec![0; 17 * 2048];
    if let Some(descriptor) = iso.get_mut(16 * 2048..) {
        descriptor.fill(b' ');
        for (at, byte) in b"\x01CD001".iter().enumerate().chain(
            label
                .bytes()
                .collect::<Vec<_>>()
                .iter()
                .enumerate()
                .map(|(at, byte)| (at + 40, byte))
        ) {
            if let Some(place) = descriptor.get_mut(at) {
                *place = *byte;
            }
        }
    }
    iso
}

#[test]
fn own_files_are_compared_with_the_releases() {
    let publisher = Publisher::new();
    let labelled = iso("PARLEX_MINIMAL_202701");
    publisher.release(
        "2027.01.15",
        "beta",
        &[
            ("plasma", "amd64", b"january".to_vec()),
            ("minimal", "amd64", labelled.clone())
        ]
    );
    publisher.release("2027.02.01", "beta", &images());
    let known = |name: &str, data: &[u8]| match examined(&publisher, name, data)
        .expect("examined")
    {
        Verdict::Known {
            release, profile, ..
        } => Some((release.to_string(), profile)),
        _ => None
    };
    // By the release in its name, by the newest, and by its label.
    assert_eq!(
        known("parlex-plasma-2027.01.15-amd64.iso", b"january"),
        Some(("2027.01.15".to_string(), Some("KDE Plasma".to_string())))
    );
    assert_eq!(
        known("download.iso", b"minimal"),
        Some(("2027.02.01".to_string(), Some("Minimal".to_string())))
    );
    assert_eq!(
        known("download.iso", &labelled),
        Some(("2027.01.15".to_string(), Some("Minimal".to_string())))
    );

    // One that says it is Parlex and is not.
    let pretends = Ok(Verdict::Pretends {
        distribution: "Parlex Linux".to_string()
    });
    let name = "Parlex-plasma-2027.01.15-amd64.iso";
    assert_eq!(examined(&publisher, name, b"other"), pretends);
    assert_eq!(
        examined(&publisher, "a.iso", &iso("PARLEX_GNOME_202701")),
        pretends
    );
    assert_eq!(
        examined(&publisher, "debian.iso", b"other"),
        Ok(Verdict::Unknown)
    );

    // Without a connection, or with a wrong signature.
    let sums = Publisher::path("2027.02.01", "SHA512SUMS");
    publisher.server.put(&sums, Page::new("changed"));
    assert!(matches!(
        examined(&publisher, "parlex.iso", b"other"),
        Err(Error::WrongSignature { .. })
    ));
    assert!(matches!(
        examined(&publisher, "debian.iso", b"other"),
        Ok(Verdict::NotCompared(_))
    ));
    publisher.server.put(&sums, Page::status(500));
    assert!(matches!(
        examined(&publisher, "debian.iso", b"other"),
        Ok(Verdict::NotCompared(Error::Unreachable { .. }))
    ));
}

/// The real list of a Parlex release, with the keys that are built in.
#[test]
fn a_real_release_is_signed_with_the_keys_that_are_built_in() {
    let sums = include_bytes!("data/SHA512SUMS");
    let parlex = distributions()
        .into_iter()
        .find(|d| d.id == "parlex")
        .expect("Parlex");
    Trust::of(&parlex).expect("the keys");
    let check = |key: &str, signature: &[u8], post_quantum: bool| {
        let cert = builtin_cert(key).expect("the key");
        check_detached(sums, signature, &cert, post_quantum)
    };
    let pq = parlex.signatures.post_quantum.expect("a post-quantum key");
    assert_eq!(
        check(&pq.key, include_bytes!("data/SHA512SUMS.sig.pq"), true),
        SignatureCheck::Good
    );
    assert_eq!(
        check(
            &parlex.signatures.pgp.key,
            include_bytes!("data/SHA512SUMS.asc"),
            false
        ),
        SignatureCheck::Good
    );
}

/// The file was written by `release/release.sh manifest` of Parlex's images
/// repository.
#[test]
fn what_parlex_writes_is_read() {
    let publisher = Publisher::new();
    let id = "2027.01.15";
    publisher.signed(id, "release.json", include_bytes!("data/release.json"));
    let offers = publisher.source().offers().expect("the release");
    let release = offers.best;
    assert_eq!(release.id.as_str(), id);
    assert_eq!(release.channel, "beta");
    assert_eq!(release.date, release.id.date());
    let mut profiles: Vec<&str> =
        release.images.iter().map(|i| i.profile.as_str()).collect();
    profiles.sort_unstable();
    assert_eq!(profiles, ["gnome", "minimal", "plasma"]);
    let image = release.image("plasma", "amd64").expect("the image");
    assert_eq!(image.file, "parlex-plasma-2027.01.15-amd64.iso");
    assert_eq!(image.size, Some(1_500_000_006));
    assert_eq!(image.min_drive, 2_000_000_000);
    assert_eq!(
        image.urls,
        [format!(
        "https://gitlab.com/api/v4/projects/1/packages/generic/parlex-iso/\
         {id}/{}",
        image.file
    )]
    );
}
