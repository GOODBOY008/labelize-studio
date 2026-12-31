//! Exercise the negotiated API through the same binary used by Studio.
use anyhow::Result;
use labelize_printer_core::{
    approval::Consent,
    design::{
        DesignDocument, DesignObject, ObjectKind, PrinterProfile, TemplateEncoding,
        TemplateLanguage,
    },
    document::DocumentKind,
    engine::{protocol::*, Client, DeviceCache},
    AppPaths, OutputFormat, Settings,
};
use std::{fs, sync::Arc};

#[test]
fn constraints_are_read_only_cached_per_query_and_discarded_on_rollback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = AppPaths::new(dir.path().join("data"))?;
    let mut client = Client::new(&paths)?;
    let cache = DeviceCache::default();
    let mut count = 0;
    for language in DocumentKind::LANGUAGES {
        for dpmm in [8, 12] {
            let query = DeviceQuery {
                language,
                dpmm,
                page_height: 512,
            };
            let actual = cache.get(&client, query)?.unwrap();
            let sdk = labelize::native::Target::new(
                labelize::Language::from_name(language.name()).unwrap(),
                dpmm,
                512,
            )?;
            let table = sdk.capabilities();
            let legacy =
                labelize_studio_engine::execute(Operation::DeviceCapabilitiesV1 { query })?;
            assert_eq!(legacy, serde_json::to_value(&table)?);
            let mut wire = legacy;
            for (i, symbol) in table.symbols.iter().enumerate() {
                wire["symbols"][i]["margins"] = serde_json::to_value(symbol.margins)?;
            }
            assert_eq!(serde_json::to_value(actual.as_ref())?, wire);
            for k in ObjectKind::BARCODES {
                let cap = actual.symbol(k).expect("missing native symbol");
                assert!(cap.requires_binding);
                count += 1;
            }
            // A sequence of edits must not start an engine process per key.
            for _ in 0..25 {
                assert!(Arc::ptr_eq(&actual, &cache.get(&client, query)?.unwrap()));
            }
        }
    }
    assert_eq!(count, 100);
    let q = DeviceQuery {
        language: DocumentKind::Epl,
        dpmm: 8,
        page_height: 512,
    };
    let original = cache.get(&client, q)?.unwrap();
    let alt = cache
        .get(
            &client,
            DeviceQuery {
                page_height: 513,
                ..q
            },
        )?
        .unwrap();
    assert_eq!(alt.page_height, 513);
    assert!(original.validate(DeviceQuery { dpmm: 12, ..q }).is_err());
    let mut bad = (*original).clone();
    bad.symbols[0].module_dots[0].min = 0;
    assert!(bad.validate(q).is_err());
    // Switching to an old adapter that lacks the operation must drop the
    // previous entries, even when it reports the same package coordinates.
    let identity = client.identity.clone();
    client
        .identity
        .capabilities
        .retain(|c| !matches!(c.as_str(), DEVICE_CAPABILITIES_V1 | DEVICE_FEEDBACK_V1));
    assert!(cache.get(&client, q)?.is_none());
    assert!(client
        .call(Operation::DeviceCapabilitiesV1 { query: q }, None)
        .is_err());
    client.identity = identity;
    let restored = cache.get(&client, q)?.unwrap();
    assert!(!Arc::ptr_eq(&original, &restored));
    client.generation += 2;
    let fresh = cache.get(&client, q)?.unwrap();
    assert!(!Arc::ptr_eq(&restored, &fresh));
    assert_eq!(fresh, original);
    Ok(())
}

#[test]
fn an_offline_draft_keeps_a_future_profile_and_rejects_unsafe_output_at_the_engine() -> Result<()> {
    let mut o = DesignObject::new(ObjectKind::Qr);
    o.variable = true;
    o.text = "{{id}}".into();
    o.x = 2.;
    o.y = 2.;
    o.width = 40.;
    o.height = 40.;
    o.style.quiet_modules = 3;
    let mut d = DesignDocument {
        version: 5,
        width_mm: 60.,
        height_mm: 60.,
        objects: vec![o],
        samples: [("id".into(), "A123".into())].into(),
        ..Default::default()
    };
    d.set_printer_profile(
        TemplateLanguage::Epl,
        PrinterProfile {
            font: "FUTURE.FNT".into(),
            encoding: TemplateEncoding::Utf8,
            epl_gap_dots: 2,
        },
    )?;
    let saved = serde_json::to_vec(&d)?;
    let loaded: DesignDocument = serde_json::from_slice(&saved)?;
    loaded.validate(8)?;
    assert_eq!(loaded, d);
    assert_eq!(serde_json::to_vec(&loaded)?, saved);
    let engine: labelize_studio_engine::design::DesignDocument = serde_json::from_slice(&saved)?;
    use labelize_studio_engine::design::TemplateLanguage as L;
    assert!(engine.to_print_template(L::Epl, 8).is_err());
    assert!(engine.to_print_template(L::Zpl, 8).is_err());
    let mut corrected = engine;
    corrected.objects[0].style.quiet_modules = 0;
    assert!(corrected.to_print_template(L::Zpl, 8).is_ok());
    assert!(corrected.to_print_template(L::Epl, 8).is_err());
    Ok(())
}

#[test]
fn media_arguments_survive_inspection_but_never_change_legacy_replies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let client = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    let bytes = b"N\nq384\nQ256,24,-7\nLO20,20,10,10\nP1\n";
    let input = root.path().join("job.epl");
    fs::write(&input, bytes)?;
    let mut settings = Settings {
        dpmm: 8,
        width_mm: 48.,
        height_mm: 32.,
        format: OutputFormat::Png,
        ..Default::default()
    };
    settings.job_policy.clock_unix_ms = Some(0);
    settings.job_policy.paper = PaperMode::Follow;
    let req = JobRequestV2 {
        input,
        settings,
        kind: DocumentKind::Epl,
        output: JobOutput::Inspect,
        expected_report_id: None,
        directory: root.path().join("private"),
    };
    let result = client.job_v4(&req, None)?;
    let report = result.report()?;
    assert_eq!(report.required_consent(), Consent::Warnings);
    assert_eq!(
        report.pages[0].findings[0].reason,
        Some(MediaReason::Offset { offset_dots: -7 })
    );
    let mut localized = report.clone();
    localized.pages[0].findings[0].message = "Any translated message".into();
    assert_eq!(localized.semantic_id()?, report.report_id);
    assert_eq!(localized.required_consent(), report.required_consent());
    localized.pages[0].findings[0].reason = Some(MediaReason::Calibration);
    assert_ne!(localized.semantic_id()?, report.report_id);
    let old: JobReplyV2 = serde_json::from_value(client.call(
        Operation::RenderJobV4 {
            request: Box::new(req.clone()),
        },
        None,
    )?)?;
    let old = old.report()?;
    assert!(old.pages[0].findings[0].reason.is_none());
    assert_eq!(old.required_consent(), report.required_consent());
    let wire = serde_json::to_value(old)?;
    assert!(wire["pages"][0]["findings"][0].get("reason").is_none());
    assert!(wire["pages"][0].get("template").is_none());
    assert!(!req.directory.exists());
    Ok(())
}
