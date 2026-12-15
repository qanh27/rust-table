//! Catalog answers per connection, loaded lazily on the metadata session and
//! dropped by `invalidate` (refresh, and after any schema-changing statement).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use rt_core::{CatalogData, CatalogRequest};

use crate::events::ConnectionHandle;

#[derive(Default)]
pub(crate) struct SchemaCache {
    connections: Mutex<HashMap<ConnectionHandle, Entry>>,
}

#[derive(Default)]
struct Entry {
    /// Bumped by every invalidation, so a load that started before one
    /// doesn't store what it read.
    generation: u64,
    data: HashMap<CatalogRequest, CatalogData>,
}

impl SchemaCache {
    pub fn get(
        &self,
        connection: ConnectionHandle,
        request: &CatalogRequest,
    ) -> Option<CatalogData> {
        self.lock().get(&connection)?.data.get(request).cloned()
    }

    pub fn generation(&self, connection: ConnectionHandle) -> u64 {
        self.lock().get(&connection).map_or(0, |e| e.generation)
    }

    /// Stores `data` unless the cache was invalidated since `generation`.
    pub fn put(
        &self,
        connection: ConnectionHandle,
        generation: u64,
        request: CatalogRequest,
        data: CatalogData,
    ) {
        let mut connections = self.lock();
        let entry = connections.entry(connection).or_default();
        if entry.generation == generation {
            entry.data.insert(request, data);
        }
    }

    pub fn invalidate(&self, connection: ConnectionHandle) {
        let mut connections = self.lock();
        let entry = connections.entry(connection).or_default();
        entry.generation += 1;
        entry.data.clear();
    }

    pub fn forget(&self, connection: ConnectionHandle) {
        self.lock().remove(&connection);
    }

    /// A poisoned lock means a panic elsewhere; the map itself is still sound.
    fn lock(&self) -> MutexGuard<'_, HashMap<ConnectionHandle, Entry>> {
        self.connections.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_load_that_raced_an_invalidation_is_not_stored() {
        let cache = SchemaCache::default();
        let c = ConnectionHandle(1);
        let data = CatalogData::Databases(vec!["main".into()]);
        let before = cache.generation(c);
        cache.invalidate(c);
        cache.put(c, before, CatalogRequest::Databases, data.clone());
        assert_eq!(cache.get(c, &CatalogRequest::Databases), None);
        cache.put(
            c,
            cache.generation(c),
            CatalogRequest::Databases,
            data.clone(),
        );
        assert_eq!(cache.get(c, &CatalogRequest::Databases), Some(data));
        cache.forget(c);
        assert_eq!(cache.get(c, &CatalogRequest::Databases), None);
    }
}
