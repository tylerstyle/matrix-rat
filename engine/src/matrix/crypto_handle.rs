//! A way to the crypto store of the running client.
//!
//! matrix-sdk keeps its crypto store to itself. We open that store anyway, before the
//! client is built, and hand it over; this keeps a weak hold of it. Two things need it:
//! the key of the device that catches messages while the account is logged out
//! (`dehydrated`) has its own slot there, which the SDK encrypts and offers no way to
//! read; and message keys taken from that device are compared with ours before they are
//! saved.
//!
//! The hold is weak on purpose. The client is the owner: a logout, a login or a restart
//! waits until the store's files are closed (`session::close`, `ActiveClientSlot`), and
//! nothing here may keep them open past it. [`CryptoHandle::open`] therefore borrows the
//! client for as long as the store is used.

use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::{Arc, Weak};

use matrix_sdk::Client;
use matrix_sdk_base::crypto::store::{DynCryptoStore, IntoCryptoStore};

#[derive(Clone, Default)]
pub struct CryptoHandle(Option<Weak<DynCryptoStore>>);

/// Says nothing of what is in the store.
impl std::fmt::Debug for CryptoHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CryptoHandle(open: {})", self.is_open())
    }
}

impl CryptoHandle {
    /// The store as the client takes it, and the way back to it.
    pub(super) fn share(store: impl IntoCryptoStore) -> (Arc<DynCryptoStore>, Self) {
        let store = store.into_crypto_store();
        let handle = Self(Some(Arc::downgrade(&store)));
        (store, handle)
    }

    /// Whether anything still holds the store.
    pub(super) fn is_open(&self) -> bool {
        self.0.as_ref().is_some_and(|weak| weak.strong_count() > 0)
    }

    /// The store, for as long as `_client` is borrowed: whoever uses it holds the client
    /// too, so the waits for the client's end see them. `None` where this session has
    /// none of ours (a client built in memory).
    pub(super) fn open<'a>(&self, _client: &'a Client) -> Option<OpenCrypto<'a>> {
        Some(OpenCrypto {
            store: self.0.as_ref()?.upgrade()?,
            client: PhantomData,
        })
    }
}

/// The crypto store while it is in use.
pub(super) struct OpenCrypto<'a> {
    store: Arc<DynCryptoStore>,
    client: PhantomData<&'a Client>,
}

impl Deref for OpenCrypto<'_> {
    type Target = DynCryptoStore;

    fn deref(&self) -> &Self::Target {
        self.store.as_ref()
    }
}
