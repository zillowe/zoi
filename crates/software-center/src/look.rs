//! What is asked of Zoi while the window is used: which packages have a
//! command or a file, and the pages of a package's manual.

use anyhow::Result;
use gpui_kit::Context;
use serde::Deserialize;

use crate::app::{Load, SoftwareCenter, View};
use crate::zoi::ask;

/// A package that has a command or file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Holder {
    /// What Zoi installs it by.
    pub source: String,
    /// Its name.
    pub name: String,
    /// The command or file.
    pub path: String
}

/// What `zoi provides --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Holders {
    /// The packages.
    pub packages: Vec<Holder>,
    /// Whether lists of files that were not fetched may have more.
    pub partial: bool
}

impl Holders {
    /// Puts what is named exactly `term` before what only has that in its
    /// name.
    fn exact_first(&mut self, term: &str) {
        let wanted = term.rsplit('/').next().unwrap_or(term);
        self.packages.sort_by_key(|holder| {
            holder.path.rsplit('/').next() != Some(wanted)
        });
    }
}

/// The packages that have the command or file `term`; `all` fetches every
/// list of files.
///
/// # Errors
///
/// Returns an error if Zoi cannot tell.
fn holders(term: &str, all: bool) -> Result<Holders> {
    let mut args = vec!["provides", "--json"];
    if all {
        args.push("--refresh");
    }
    // It may begin with a dash.
    args.extend(["--", term]);
    let mut found: Holders = serde_json::from_str(&ask(&args)?)?;
    found.exact_first(term);
    Ok(found)
}

/// A package's manual, being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manual {
    /// The package, by its source.
    pub source: String,
    /// The names of its pages (`btop.1`).
    pub pages: Load<Vec<String>>,
    /// The page that is open.
    pub page: String,
    /// Its text.
    pub text: Load<String>
}

/// The page a manual opens at: the one named as the package, which is about
/// its command, or the first.
fn first_page<'a>(pages: &'a [String], source: &str) -> Option<&'a String> {
    let name = source.rsplit('/').next().unwrap_or(source);
    let name = name.split(':').next().unwrap_or(name);
    pages
        .iter()
        .find(|page| {
            page.rsplit_once('.').is_some_and(|(stem, _)| stem == name)
        })
        .or_else(|| pages.first())
}

impl SoftwareCenter {
    /// Looks which packages have the command or file that is searched for.
    pub fn look_within(&mut self, all: bool, cx: &mut Context<Self>) {
        let term = self.query.trim().to_string();
        if term.is_empty() {
            return;
        }
        self.within = Some((term.clone(), Load::Loading));
        cx.notify();
        if !self.options.live {
            return;
        }
        cx.spawn(async move |this, cx| {
            let looked = term.clone();
            let found = cx
                .background_executor()
                .spawn(async move { holders(&looked, all) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Something else is searched for by now.
                if this.within.as_ref().is_some_and(|(now, _)| *now == term) {
                    let found = match found {
                        Ok(found) => Load::Ready(found),
                        Err(error) => Load::Failed(format!("{error:#}"))
                    };
                    this.within = Some((term, found));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the manual of the package `source`.
    pub fn open_manual(&mut self, source: String, cx: &mut Context<Self>) {
        if self
            .manual
            .as_ref()
            .is_none_or(|open| open.source != source)
        {
            self.manual = Some(Manual {
                source: source.clone(),
                pages: Load::Loading,
                page: String::new(),
                text: Load::Loading
            });
            self.read_pages(source.clone(), cx);
        }
        self.go(View::Manual(source), cx);
    }

    /// Reads which pages the manual of `source` has, and then one.
    fn read_pages(&self, source: String, cx: &mut Context<Self>) {
        if !self.options.live {
            return;
        }
        cx.spawn(async move |this, cx| {
            let of = source.clone();
            let pages = cx
                .background_executor()
                .spawn(async move {
                    ask(&["man", "--list", "--raw", "--", &of]).map(|text| {
                        text.lines()
                            .map(str::to_string)
                            .filter(|line| !line.is_empty())
                            .collect::<Vec<_>>()
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.take_pages(
                    &source,
                    pages.map_err(|error| format!("{error:#}")),
                    cx
                );
            });
        })
        .detach();
    }

    /// Takes in which `pages` the manual of `source` has, and opens one.
    pub fn take_pages(
        &mut self,
        source: &str,
        pages: Result<Vec<String>, String>,
        cx: &mut Context<Self>
    ) {
        let Some(open) =
            self.manual.as_mut().filter(|open| open.source == source)
        else {
            return;
        };
        let first = match pages {
            Ok(pages) => {
                let first = first_page(&pages, source).cloned();
                open.pages = Load::Ready(pages);
                first
            }
            Err(error) => {
                open.pages = Load::Failed(error);
                None
            }
        };
        if let Some(first) = first {
            self.turn_page(first, cx);
        }
        cx.notify();
    }

    /// Opens `page` of the manual that is open.
    pub fn turn_page(&mut self, page: String, cx: &mut Context<Self>) {
        let Some(open) = &mut self.manual else {
            return;
        };
        open.page.clone_from(&page);
        open.text = Load::Loading;
        let source = open.source.clone();
        cx.notify();
        if !self.options.live {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (of, wanted) = (source.clone(), page.clone());
            let text = cx
                .background_executor()
                .spawn(async move {
                    ask(&["man", "--text", "--page", &wanted, "--", &of])
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(open) = &mut this.manual
                    && open.source == source
                    && open.page == page
                {
                    open.text = match text {
                        Ok(text) => Load::Ready(text),
                        Err(error) => Load::Failed(format!("{error:#}"))
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_opens_at_the_command() {
        let pages = |names: &[&str]| -> Vec<String> {
            names.iter().map(ToString::to_string).collect()
        };
        let all = pages(&["a.1", "git.1", "git.7"]);
        let first = |all: &[String], source| first_page(all, source).cloned();
        assert_eq!(first(&all, "#z@main/git:docs").as_deref(), Some("git.1"));
        assert_eq!(first(&all, "#z@main/other").as_deref(), Some("a.1"));
        assert_eq!(first(&[], "#z@main/git"), None);
    }

    #[test]
    fn what_has_a_command_is_read() {
        let printed = r##"{"schema": "zoi.provides.v1", "term": "magick",
            "partial": true, "packages": [{"source": "#z@main/x",
            "name": "x", "path": "bin/magick-more"}, {"source": "#z@main/imagemagick",
            "name": "imagemagick", "sub_package": null, "repo": "main",
            "registry": "z", "version": "7", "path": "/usr/bin/magick"}]}"##;
        let mut found: Holders = serde_json::from_str(printed).expect("read");
        found.exact_first("bin/magick");
        assert!(found.partial);
        let first = found.packages.first().expect("one");
        assert_eq!(first.path, "/usr/bin/magick");
    }
}
