//! Package completion: which candidates `zoi complete` offers for the word
//! being typed, and how each shell receives them.

use clap_complete::Shell;
use zoi::cmd::complete::{filter, format_candidate};

fn candidates() -> Vec<(String, String)> {
    [
        ("@core/zoi", "Package manager"),
        ("@core/gcc:libgcc", "GCC runtime"),
        ("#other@main/zoi", "A fork"),
        ("zoi", "Package manager"),
        ("gcc:libgcc", "GCC runtime")
    ]
    .iter()
    .map(|(v, d)| ((*v).to_string(), (*d).to_string()))
    .collect()
}

fn values(current: &str) -> Vec<String> {
    filter(candidates(), current)
        .into_iter()
        .map(|(value, _)| value)
        .collect()
}

#[test]
fn the_typed_prefix_picks_the_kind_of_name() {
    // Bare names (active repositories) unless a source form is typed.
    assert_eq!(values("zo"), ["zoi"]);
    assert_eq!(values("@"), ["@core/zoi"]);
    assert_eq!(values("#"), ["#other@main/zoi"]);
    assert_eq!(values("@nothing"), Vec::<String>::new());
}

#[test]
fn sub_packages_appear_once_a_colon_is_typed() {
    // Each package once in the list, not once per sub-package.
    assert_eq!(values(""), ["zoi"]);
    assert_eq!(values("gcc:"), ["gcc:libgcc"]);
    assert_eq!(values("@core/gcc:"), ["@core/gcc:libgcc"]);
    assert_eq!(values("@core/gcc:x"), Vec::<String>::new());
}

#[test]
fn each_shell_gets_its_own_format() {
    // zsh's _describe splits on the first unescaped colon.
    assert_eq!(
        format_candidate(Shell::Zsh, "@core/gcc:libgcc", "GCC runtime"),
        "@core/gcc\\:libgcc:GCC runtime"
    );
    assert_eq!(
        format_candidate(Shell::Fish, "@core/zoi", "Package manager"),
        "@core/zoi\tPackage manager"
    );
    // A description cannot start a second candidate.
    assert_eq!(
        format_candidate(Shell::Bash, "zoi", "line one\nline two"),
        "zoi\tline one line two"
    );
}
