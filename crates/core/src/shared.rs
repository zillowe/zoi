use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A `T` that costs nothing to copy: the copies share it until one of them
/// is changed. The file lists of installed packages are kept in one, since
/// all packages are listed often and their files are most of what is known.
///
/// It is read and written like the `T` itself, also by serde.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared<T>(Arc<T>);

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self(Arc::new(value))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T: PartialEq> PartialEq<T> for Shared<T> {
    fn eq(&self, other: &T) -> bool {
        *self.0 == *other
    }
}

impl<T: FromIterator<A>, A> FromIterator<A> for Shared<T> {
    fn from_iter<I: IntoIterator<Item = A>>(items: I) -> Self {
        T::from_iter(items).into()
    }
}

impl<T: IntoIterator + Clone> IntoIterator for Shared<T> {
    type Item = T::Item;
    type IntoIter = T::IntoIter;

    fn into_iter(self) -> T::IntoIter {
        Arc::unwrap_or_clone(self.0).into_iter()
    }
}

#[allow(
    clippy::into_iter_without_iter,
    reason = "it has the `iter` of what it holds"
)]
impl<'a, T> IntoIterator for &'a Shared<T>
where
    &'a T: IntoIterator
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&*self.0).into_iter()
    }
}

impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(
        &self,
        serializer: S
    ) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_to_a_copy_leaves_the_others() {
        let first: Shared<Vec<String>> = vec!["a".to_string()].into();
        let mut second = first.clone();
        assert!(Arc::ptr_eq(&first.0, &second.0));
        second.push("b".to_string());
        assert_eq!(first, vec!["a".to_string()]);
        assert_eq!(second.len(), 2);
    }

    #[test]
    fn it_is_written_as_what_it_holds() {
        let files: Shared<Vec<String>> =
            ["a", "b"].into_iter().map(String::from).collect();
        let text = serde_json::to_string(&files).expect("written");
        assert_eq!(text, r#"["a","b"]"#);
        let read: Shared<Vec<String>> =
            serde_json::from_str(&text).expect("read");
        assert_eq!(read, files);
    }
}
