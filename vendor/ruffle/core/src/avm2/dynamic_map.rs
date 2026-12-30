use crate::avm2::object::Object;
use crate::string::AvmString;
use fnv::FnvBuildHasher;
use gc_arena::Collect;
use hashbrown::HashTable;
use hashbrown::hash_table::Entry;
use std::cell::Cell;
use std::hash::{BuildHasher, Hash};

#[derive(Debug, Collect, Copy, Clone)]
#[collect(no_drop)]
pub struct DynamicProperty<V> {
    pub value: V,
    pub enumerable: bool,
}

#[derive(Eq, PartialEq, Hash, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum DynamicKey<'gc> {
    String(AvmString<'gc>),
    // When the name parses as a non-negative integer, we use that integer as the key
    // See `ScriptObject::get_property_local` and `ScriptObject::set_property_local`.
    // This is observable when iterating over the object keys, as the key
    // can be `number`
    Uint(u32),
    Object(Object<'gc>),
}

#[derive(Debug, Clone, Collect)]
#[collect(no_drop)]
struct DynamicMapInner<K, V> {
    table: HashTable<(K, DynamicProperty<V>)>,
    #[collect(require_static)]
    hasher: FnvBuildHasher,
    // The last index that was given back to flash
    #[collect(require_static)]
    public_index: Cell<usize>,
    // The actual bucket index that represents where an item is in the table
    #[collect(require_static)]
    real_index: Cell<usize>,
}

/// A HashMap designed for dynamic properties on an object.
///
/// Lazily allocates its inner `HashTable` + iteration cursors only when a dynamic
/// property is actually inserted, shrinking EVERY sealed/non-dynamic `ScriptObjectData`
/// (`Sprite`, `MovieClip`, `Event`, `Function`, `Class`, `Vo`) by 40 bytes (falling into
/// a smaller mimalloc slab class!).
#[derive(Debug, Clone, Collect)]
#[collect(no_drop)]
pub struct DynamicMap<K, V> {
    inner: Option<Box<DynamicMapInner<K, V>>>,
}

impl<K: Eq + Hash, V> Default for DynamicMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash, V> DynamicMapInner<K, V> {
    fn new() -> Self {
        Self {
            table: HashTable::new(),
            hasher: FnvBuildHasher::default(),
            public_index: Cell::new(0),
            real_index: Cell::new(0),
        }
    }

    fn hash_key(&self, key: &K) -> u64 {
        self.hasher.hash_one(key)
    }

    fn public_to_real_index(&self, index: usize) -> Option<usize> {
        let mut count = 0;
        let num_buckets = self.table.num_buckets();

        for i in 0..num_buckets {
            if let Some((_, v)) = self.table.get_bucket(i)
                && v.enumerable
            {
                count += 1;

                if count >= index {
                    return Some(i);
                }
            }
        }

        None
    }
}

impl<K: Eq + Hash, V> DynamicMap<K, V> {
    pub fn new() -> Self {
        Self { inner: None }
    }

    pub fn get(&self, key: &K) -> Option<&DynamicProperty<V>> {
        let inner = self.inner.as_deref()?;
        let hash = inner.hash_key(key);
        inner.table.find(hash, |(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        let Some(inner) = self.inner.as_deref() else {
            return false;
        };
        let hash = inner.hash_key(key);
        inner.table.find(hash, |(k, _)| k == key).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &DynamicProperty<V>)> {
        self.inner
            .iter()
            .flat_map(|i| i.table.iter())
            .map(|(k, v)| (k, v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.inner
            .iter()
            .flat_map(|i| i.table.iter())
            .map(|(k, _)| k)
    }

    pub fn len(&self) -> usize {
        self.inner.as_deref().map_or(0, |i| i.table.len())
    }

    pub fn is_empty(&self) -> bool {
        self.inner.as_deref().is_none_or(|i| i.table.is_empty())
    }

    pub fn insert(&mut self, key: K, new_value: V) {
        let inner = self
            .inner
            .get_or_insert_with(|| Box::new(DynamicMapInner::new()));
        let hash = inner.hash_key(&key);

        match inner
            .table
            .entry(hash, |(k, _)| *k == key, |(k, _)| inner.hasher.hash_one(k))
        {
            Entry::Occupied(mut occupied) => {
                // NOTE: When inserting a new value into an already-occupied entry,
                // the value of the `enumerable` field isn't reset to `true`
                occupied.get_mut().1.value = new_value;
            }
            Entry::Vacant(vacant) => {
                vacant.insert((
                    key,
                    DynamicProperty {
                        value: new_value,
                        enumerable: true,
                    },
                ));
            }
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<DynamicProperty<V>> {
        let inner = self.inner.as_deref_mut()?;
        let hash = inner.hash_key(key);

        match inner.table.find_entry(hash, |(k, _)| k == key) {
            Ok(occupied) => Some(occupied.remove().0.1),
            Err(_) => None,
        }
    }

    // NOTE: Per the docs on `HashTable::find_bucket_index`, bucket indices are
    // "only meaningful as long as the table is not resized and no entries are
    // added or removed". The current implementation uses tombstones and never
    // moves elements, so indices of other entries are preserved on removal in
    // practice, but this is not a guaranteed API contract and should not be
    // relied on long-term.
    // https://docs.rs/hashbrown/0.16.1/hashbrown/struct.HashTable.html#method.find_bucket_index
    pub fn next(&self, index: usize) -> Option<usize> {
        let inner = self.inner.as_deref()?;
        // Start iteration from the beginning
        if index == 0 {
            if let Some(real) = inner.public_to_real_index(1) {
                inner.real_index.set(real);
                inner.public_index.set(1);
                return Some(1);
            } else {
                inner.public_index.set(0);
                inner.real_index.set(0);
                return None;
            }
        }
        // If the public index is zero than this is the first time this is being enumerated,
        // if index != self.public_index, then we are enumerating twice OR we mutated while enumerating.
        //
        // Regardless of the reason, we just need to sync the supplied index to the real index.
        if inner.public_index.get() == 0 || index != inner.public_index.get() {
            if let Some(real) = inner.public_to_real_index(index) {
                // Pick up where we left off in the iteration
                // See https://github.com/adobe/avmplus/blob/858d034a3bd3a54d9b70909386435cf4aec81d21/core/avmplusHashtable.cpp#L395
                inner.real_index.set(real);
                inner.public_index.set(index);
            } else {
                inner.public_index.set(0);
                inner.real_index.set(0);
                return None;
            }
        }

        let real = inner.real_index.get() + 1;
        let num_buckets = inner.table.num_buckets();

        if !inner.table.is_empty() && real < num_buckets {
            for i in real..num_buckets {
                if let Some((_, v)) = inner.table.get_bucket(i)
                    && v.enumerable
                {
                    inner.real_index.set(i);
                    inner.public_index.set(inner.public_index.get() + 1);
                    return Some(inner.public_index.get());
                }
            }
        }

        None
    }

    pub fn pair_at(&self, index: usize) -> Option<&(K, DynamicProperty<V>)> {
        let inner = self.inner.as_deref()?;
        let real_index = if inner.public_index.get() == 0 || inner.public_index.get() != index {
            inner.public_to_real_index(index)?
        } else {
            inner.real_index.get()
        };

        inner.table.get_bucket(real_index)
    }

    pub fn key_at(&self, index: usize) -> Option<&K> {
        self.pair_at(index).map(|(k, _)| k)
    }

    pub fn value_at(&self, index: usize) -> Option<&V> {
        self.pair_at(index).map(|(_, p)| &p.value)
    }

    pub fn set_enumerable(&mut self, key: &K, enumerable: bool) {
        let Some(inner) = self.inner.as_deref_mut() else {
            return;
        };
        let hash = inner.hash_key(key);

        if let Some((_, prop)) = inner.table.find_mut(hash, |(k, _)| k == key) {
            prop.enumerable = enumerable;
        }
    }
}

#[cfg(test)]
mod tests {

    use super::DynamicMap;

    #[test]
    fn test_dynamic_map() {
        let mut map: DynamicMap<&'static str, i32> = DynamicMap::new();
        map.insert("a", 0);
        map.insert("b", 0);
        map.insert("c", 0);
        map.insert("d", 0);
        let mut current = 0;
        while let Some(next) = map.next(current) {
            if current == 2 {
                map.insert("e", 0);
                map.insert("f", 0);
            }
            println!("{}", map.key_at(current).unwrap());
            current = next;
        }
        println!("next");
        current = 0;
        while let Some(next) = map.next(current) {
            println!("{}", map.key_at(current).unwrap());
            current = next;
        }
    }
}
