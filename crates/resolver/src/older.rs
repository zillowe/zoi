//! Resolving with older builds of some packages.
//!
//! A registry has a new recipe before the build of it is published. To find
//! out what can be installed meanwhile, the solver runs again in a [`View`]
//! of the registries in which such packages are at their last published
//! build: their recipes and database rows are replaced by those of that
//! build. A view holds for the thread that entered it, until what [`enter`]
//! returned is dropped, so nothing else that runs meanwhile sees it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// What is read instead of the registries' own files.
#[derive(Debug, Default)]
pub struct View {
    /// The recipe of the older build, by the path of the registry's recipe.
    pub recipes: HashMap<PathBuf, PathBuf>,
    /// The database with the older builds, by registry handle.
    pub databases: HashMap<String, PathBuf>
}

thread_local! {
    /// The view this thread reads through, with its number.
    static VIEW: RefCell<Option<(u64, Rc<View>)>> = const { RefCell::new(None) };
}

/// Ends the view it was returned for when it is dropped.
#[derive(Debug)]
#[must_use]
pub struct Entered {
    /// What this thread read through before.
    before: Option<(u64, Rc<View>)>
}

impl Drop for Entered {
    fn drop(&mut self) {
        let before = self.before.take();
        VIEW.with(|current| *current.borrow_mut() = before);
    }
}

/// Has this thread read the registries through `view`.
pub fn enter(view: View) -> Entered {
    /// The number of the next view.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let before =
        VIEW.with(|current| current.replace(Some((number, Rc::new(view)))));
    Entered { before }
}

/// The number of the view this thread reads through, 0 without one. What is
/// kept for the run is kept by it: a view has other answers.
pub(crate) fn number() -> u64 {
    VIEW.with(|current| current.borrow().as_ref().map_or(0, |(n, _)| *n))
}

/// The recipe to read for the registry's recipe at `path`: that of the older
/// build in this thread's view, if it has one.
#[must_use]
pub fn recipe(path: &Path) -> Option<PathBuf> {
    VIEW.with(|current| current.borrow().as_ref()?.1.recipes.get(path).cloned())
}

/// The database to read for registry `handle` in this thread's view, if it
/// has one.
#[must_use]
pub fn database(handle: &str) -> Option<PathBuf> {
    VIEW.with(|current| {
        current.borrow().as_ref()?.1.databases.get(handle).cloned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_holds_for_its_thread_until_it_is_dropped() {
        let path = Path::new("/registry/core/a/a.pkg.lua");
        assert_eq!(recipe(path), None);
        assert_eq!(number(), 0);
        let entered = enter(View {
            recipes: HashMap::from([(path.into(), "/older/a.pkg.lua".into())]),
            databases: HashMap::from([("r".into(), "/older/r.db".into())])
        });
        assert_eq!(recipe(path), Some("/older/a.pkg.lua".into()));
        assert_eq!(database("r"), Some("/older/r.db".into()));
        assert_eq!(database("other"), None);
        assert_ne!(number(), 0);
        let elsewhere = std::thread::spawn(|| database("r")).join();
        assert_eq!(elsewhere.ok(), Some(None));
        drop(entered);
        assert_eq!(database("r"), None);
        assert_eq!(number(), 0);
    }
}
