//! The cache holds data only. Holding a client here would prevent engine
//! activation, which must acquire the exclusive usage lease.
use super::{
    protocol::{DeviceCapabilities, DeviceQuery},
    Client, Identity, Operation,
};
use anyhow::Result;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Entries {
    owner: Option<(Identity, u64)>,
    items: VecDeque<(DeviceQuery, Arc<DeviceCapabilities>)>,
}

/// A bounded, read-only inspector cache. Query on a worker thread. Concurrent
/// readers of the same design share a single request. Failures are never
/// memoized as positive claims about the printer.
#[derive(Default)]
pub struct DeviceCache {
    entries: Mutex<Entries>,
}

#[derive(Debug)]
struct InvalidLimits;

impl std::fmt::Display for InvalidLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Invalid device capability response")
    }
}

impl DeviceCache {
    /// A malformed reply must never be memoized or polled like a transient outage.
    pub fn invalid_reply(error: &anyhow::Error) -> bool {
        error.is::<InvalidLimits>() || error.is::<serde_json::Error>()
    }

    pub fn get(
        &self,
        client: &Client,
        query: DeviceQuery,
    ) -> Result<Option<Arc<DeviceCapabilities>>> {
        self.lookup(&client.identity, client.generation, query, || {
            Ok(serde_json::from_value(
                client.call(Operation::DeviceCapabilitiesV1 { query }, None)?,
            )?)
        })
    }

    fn lookup(
        &self,
        identity: &Identity,
        generation: u64,
        query: DeviceQuery,
        load: impl FnOnce() -> Result<DeviceCapabilities>,
    ) -> Result<Option<Arc<DeviceCapabilities>>> {
        query.validate()?;
        let mut cache = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache
            .owner
            .as_ref()
            .is_none_or(|(previous, g)| previous != identity || *g != generation)
        {
            cache.items.clear();
            cache.owner = Some((identity.clone(), generation));
        }
        if !identity.supports_device_capabilities() {
            return Ok(None);
        }
        if let Some((_, data)) = cache.items.iter().find(|(key, _)| *key == query) {
            return Ok(Some(data.clone()));
        }
        let data = load()?;
        data.validate_reply(query, identity.supports_device_feedback())
            .map_err(|e| e.context(InvalidLimits))?;
        let data = Arc::new(data);
        cache.items.push_front((query, data.clone()));
        cache.items.truncate(16);
        Ok(Some(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::DocumentKind, engine::protocol::*};
    use std::cell::Cell;

    #[test]
    fn invalidates_every_identity_part_and_refuses_to_reuse_a_failed_query() -> Result<()> {
        let cache = DeviceCache::default();
        let calls = Cell::new(0);
        let query = DeviceQuery {
            language: DocumentKind::Zpl,
            dpmm: 8,
            page_height: 320,
        };
        let load = || {
            calls.set(calls.get() + 1);
            Ok(DeviceCapabilities {
                version: 1,
                language: query.language,
                dpmm: query.dpmm,
                page_height: query.page_height,
                page_width: DotRange { min: 2, max: 200 },
                continuous: false,
                gap_dots: None,
                encodings: vec!["utf8".into()],
                fonts: vec![],
                font_path: None,
                text_rotations: vec![0],
                text_blocks: true,
                reverse: true,
                symbols: vec![SymbolCapabilities {
                    kind: "example".into(),
                    quiet: [1; 4],
                    symmetric_quiet: 1,
                    margins: None,
                    rotations: vec![0],
                    module_dots: vec![DotRange { min: 1, max: 2 }],
                    rectangular: None,
                    pdf417: None,
                    requires_binding: true,
                }],
            })
        };
        let initial = Identity {
            protocol: 1,
            labelize_version: "1.0.0".into(),
            revision: 1,
            target: "platform-a".into(),
            capabilities: vec![DEVICE_CAPABILITIES_V1.into()],
            design_versions: vec![3],
        };
        assert!(cache
            .lookup(&initial, 0, query, || anyhow::bail!("offline"))
            .is_err());
        let bad = cache
            .lookup(&initial, 0, query, || {
                let mut data = load()?;
                data.page_height += 1;
                Ok(data)
            })
            .unwrap_err();
        assert!(DeviceCache::invalid_reply(&bad));

        let mut reply = load()?;
        reply.validate_reply(query, false)?;
        assert!(reply.validate_reply(query, true).is_err());
        reply.symbols[0].margins = Some(MarginPolicy {
            symbology: "example".into(),
            design_modules: [1; 4],
            encoder_modules: [0; 4],
            inspection_modules: Some([1; 4]),
            unchecked_reason: None,
        });
        reply.validate_reply(query, true)?;
        assert!(reply.validate_reply(query, false).is_err());
        let legacy = cache.lookup(&initial, 0, query, || Ok(reply)).unwrap_err();
        assert!(DeviceCache::invalid_reply(&legacy));
        calls.set(0);
        let mut next = initial.clone();
        for (i, (version, revision, platform, generation)) in [
            ("1.0.0", 1, "platform-a", 0),
            ("1.0.1", 1, "platform-a", 0),
            ("1.0.1", 2, "platform-a", 0),
            ("1.0.1", 2, "platform-b", 0),
            ("1.0.1", 2, "platform-b", 1),
            ("1.0.0", 1, "platform-a", 2),
        ]
        .into_iter()
        .enumerate()
        {
            next.labelize_version = version.into();
            next.revision = revision;
            next.target = platform.into();
            for _ in 0..50 {
                let result = cache.lookup(&next, generation, query, load)?.unwrap();
                assert_eq!(result.language, DocumentKind::Zpl);
            }
            assert_eq!(calls.get(), i + 1);
        }
        let mut offline = initial.clone();
        offline.capabilities.clear();
        assert!(cache.lookup(&offline, 3, query, load)?.is_none());
        assert_eq!(calls.get(), 6);
        assert!(cache.lookup(&initial, 4, query, load)?.is_some());
        assert_eq!(calls.get(), 7);

        // The initial entry plus fifteen distinct heights fill the cache.
        // The next insertion evicts the first entry. Existing readers keep their Arc.
        let for_height = |page_height| {
            cache.lookup(
                &initial,
                4,
                DeviceQuery {
                    page_height,
                    ..query
                },
                || {
                    let mut data = load()?;
                    data.page_height = page_height;
                    Ok(data)
                },
            )
        };
        let first = for_height(320)?.unwrap();
        for height in 321..=335 {
            for_height(height)?;
        }
        assert!(Arc::ptr_eq(&first, &for_height(320)?.unwrap()));
        let latest = for_height(336)?.unwrap();
        assert!(!Arc::ptr_eq(&first, &for_height(320)?.unwrap()));
        assert!(Arc::ptr_eq(&latest, &for_height(336)?.unwrap()));
        Ok(())
    }
}
