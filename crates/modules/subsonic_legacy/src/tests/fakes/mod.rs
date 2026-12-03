//! Minimal in-memory fakes for `Directory`, `Catalog`, and `Activity`.

mod activity;
mod catalog;
mod directory;

pub(super) use activity::FakeActivity;
pub(super) use catalog::FakeCatalog;
pub(super) use directory::FakeDirectory;

use timbre_kernel::{Cursor, Page, PageRequest};

fn slice_page<T: Clone>(items: &[T], page: PageRequest<'_>) -> Page<T> {
    let offset: usize = page
        .cursor
        .and_then(|c| c.as_str().parse().ok())
        .unwrap_or(0);
    let end = offset.saturating_add(page.limit).min(items.len());
    let slice = if offset < items.len() {
        items[offset..end].to_vec()
    } else {
        Vec::new()
    };
    let next = (end < items.len()).then(|| Cursor::new(end.to_string()));
    Page { items: slice, next }
}
