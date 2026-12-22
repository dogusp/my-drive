//! What Microsoft's change feed says (`crates/onedrive`), in the words of the state database
//! (`crates/state`). Nothing is judged here: both crates check their own input, and what one
//! accepts and the other does not makes the whole page refused, never an item left out.

use my_drive_onedrive as provider;
use my_drive_state::{
    Answer, DeltaItem, DeltaLink, DeltaPage, InvalidValue, ItemId, ItemKind, PageLink, RemoteEntry,
    ResyncKind, Tombstone, UnusableItem, UnusableReason,
};

/// A page as the state database takes it.
pub(crate) fn page(page: provider::DeltaPage) -> Result<DeltaPage, InvalidValue> {
    Ok(DeltaPage {
        items: page
            .items
            .into_iter()
            .map(change)
            .collect::<Result<_, _>>()?,
        link: match page.link {
            provider::DeltaPageLink::Next(link) => PageLink::Next(DeltaLink::new(link.as_str())?),
            provider::DeltaPageLink::Final(link) => PageLink::Final(DeltaLink::new(link.as_str())?),
        },
    })
}

/// What the provider said about a resync; what it left open is the more careful kind.
pub(crate) fn resync(kind: provider::ResyncKind) -> ResyncKind {
    match kind {
        provider::ResyncKind::ApplyDifferences => ResyncKind::ApplyDifferences,
        _ => ResyncKind::UploadDifferences,
    }
}

/// The provider's answer about one item it was asked for by id.
pub(crate) fn answer(answer: provider::ItemAnswer) -> Result<Answer, InvalidValue> {
    Ok(match answer {
        provider::ItemAnswer::Present(item) => {
            Answer::Item(change(provider::ItemChange::Present(*item))?)
        }
        provider::ItemAnswer::Unusable(item) => {
            Answer::Item(change(provider::ItemChange::Unusable(*item))?)
        }
        provider::ItemAnswer::Gone(_) => Answer::NotFound,
    })
}

/// An item's id as the provider takes it.
pub(crate) fn asked(id: &ItemId) -> Option<provider::ItemId> {
    provider::ItemId::new(id.as_str()).ok()
}

fn id(id: &provider::ItemId) -> Result<ItemId, InvalidValue> {
    ItemId::new(id.as_str())
}

fn parent(parent: Option<&provider::ParentReference>) -> Result<Option<ItemId>, InvalidValue> {
    parent.map(|parent| id(&parent.id)).transpose()
}

fn change(change: provider::ItemChange) -> Result<DeltaItem, InvalidValue> {
    Ok(match change {
        provider::ItemChange::Present(item) => {
            let hash = match &item.kind {
                provider::ItemKind::File { hash, .. } => hash.known().map(|hash| hash.to_string()),
                _ => None,
            };
            let kind = kind(&item.kind);
            DeltaItem::Present(RemoteEntry {
                id: id(&item.id)?,
                // The top folder is in nothing, whatever Graph adds to it.
                parent: if kind == ItemKind::Root {
                    None
                } else {
                    parent(item.parent.as_ref())?
                },
                name: item.name.as_str().to_owned(),
                kind,
                size: item.size,
                hash,
                etag: item.etag,
                ctag: item.ctag,
                modified_ms: item.modified.map(provider::Timestamp::unix_millis),
            })
        }
        provider::ItemChange::Unusable(item) => DeltaItem::Unusable(UnusableItem {
            id: id(&item.id)?,
            reason: match item.reason {
                provider::UnusableReason::NoParent => UnusableReason::NoParent,
                provider::UnusableReason::InvalidParent => UnusableReason::InvalidParent,
                provider::UnusableReason::OwnParent => UnusableReason::OwnParent,
                provider::UnusableReason::OtherDrive => UnusableReason::OtherDrive,
                // `Name`, and what a later version of the crate adds: the item is held back
                // either way.
                _ => UnusableReason::Name,
            },
            name: item.name,
            parent: item.parent.as_ref().map(id).transpose()?,
        }),
        provider::ItemChange::Deleted(item) => DeltaItem::Deleted(Tombstone {
            id: id(&item.id)?,
            parent: parent(item.parent.as_ref())?,
            name: item.name.map(|name| name.as_str().to_owned()),
            // Graph may leave out what a deleted item was.
            kind: Some(kind(&item.kind)).filter(|kind| *kind != ItemKind::Unknown),
        }),
    })
}

fn kind(kind: &provider::ItemKind) -> ItemKind {
    match kind {
        provider::ItemKind::Root => ItemKind::Root,
        provider::ItemKind::Folder { .. } => ItemKind::Folder,
        provider::ItemKind::File { .. } => ItemKind::File,
        provider::ItemKind::Package { .. } => ItemKind::Package,
        provider::ItemKind::Shortcut(_) => ItemKind::Shortcut,
        // `Unknown`, and what a later version of the crate adds.
        _ => ItemKind::Unknown,
    }
}
