//! A long text substitution reaches a fixed barcode after the background
//! has been printed. The original sample value and template must stay fixed.
use anyhow::Result;
use labelize_printer_core::{
    approval::Consent,
    document::{DocumentKind, FILLED_JOB},
    engine::{protocol::*, Client},
    AppPaths,
};
use serde_json::json;
use std::fs;

#[test]
fn a_new_record_is_checked_against_the_actual_final_ink() -> Result<()> {
    let root = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    for (lang, kind, ellipse) in [
        ("zpl", DocumentKind::Zpl, false),
        ("epl", DocumentKind::Epl, false),
        ("cpcl", DocumentKind::Cpcl, false),
        ("tspl", DocumentKind::Tspl, false),
        ("dpl", DocumentKind::Dpl, false),
        ("dpl", DocumentKind::Dpl, true),
    ] {
        let mut objects = vec![
            json!({"kind":"code128","x":46,"y":3.5,"width":35,"height":8,
                "text":"ABC123","font_mm":4,"stroke_mm":0.5,"style":{"background":"white","horizontal":"center"}}),
            json!({"kind":"text","x":5,"y":3,"width":35,"height":16,"text":"{{side}}",
                "font_mm":12,"stroke_mm":0.5,"variable":true}),
        ];
        // Fit the sample in each printer's resident font. Once chosen,
        // the same font and placement apply to both records.
        if matches!(lang, "epl" | "cpcl") {
            objects[1]["font_mm"] = json!(8);
        }
        if ellipse {
            objects.push(json!({"kind":"ellipse","x":86,"y":30,"width":4,"height":5,
                "font_mm":4,"text":"","stroke_mm":0.5,"style":{"filled":true}}));
        }
        let source = root.path().join("source");
        let mut design = json!({"version":3,"width_mm":100,"height_mm":40,
            "objects":objects,"samples":{"side":"AB12"}});
        if lang == "epl" {
            design["version"] = json!(5);
            design["printer_profiles"] =
                json!({"epl":{"encoding":"ascii","font":"","epl_gap_dots":24}});
        }
        fs::write(&source, serde_json::to_vec(&design)?)?;
        let mut template = None;
        let mut prior = None;
        for (value, damaged) in [("AB12", false), ("ABCD1234567", true)] {
            let dir = tempfile::tempdir_in(root.path())?;
            let request = dir.path().join("request.json");
            let directory = dir.path().join("artifacts");
            let settings = labelize_printer_core::Settings {
                width_mm: 100.,
                height_mm: 40.,
                dpmm: 8,
                format: labelize_printer_core::OutputFormat::Png,
                output_dir: dir.path().join("out"),
                job_policy: JobPolicy {
                    paper: PaperMode::Fixed,
                    clock_unix_ms: Some(0),
                    declared_copies: false,
                },
                ..Default::default()
            };
            fs::write(
                &request,
                serde_json::to_vec(&json!({"input":source,"kind":"design","settings":settings,
                "template":{"language":lang,"values":{"side":value}}}))?,
            )?;
            assert_eq!(
                engine.call(
                    Operation::BindDesignV1 {
                        request,
                        directory: directory.clone()
                    },
                    None
                )?,
                true
            );
            let path = directory.join(TEMPLATE_MAP);
            let digest = JobReportV2::input_digest(&fs::read(&path)?);
            let map = TemplateMap::load(&path, &digest)?;
            assert_eq!(
                map.template_sha256,
                *template.get_or_insert_with(|| map.template_sha256.clone())
            );
            let mut req = JobRequestV2 {
                input: directory.join(FILLED_JOB),
                directory: dir.path().join("output"),
                kind,
                settings,
                output: JobOutput::Inspect,
                expected_report_id: None,
            };
            let reply = engine.bound_output(&req, &digest, None)?;
            let report = reply.report()?;
            let item = &report.coverage.as_ref().unwrap().pages[0][0];
            assert_eq!(item.source.object, 1);
            assert_eq!(
                report.damaged_barcodes(),
                usize::from(damaged),
                "{lang} {value}"
            );
            assert_eq!(
                report.required_consent(),
                if damaged {
                    Consent::DamagedBarcodes
                } else {
                    Consent::NoWarnings
                }
            );
            if damaged {
                assert_ne!(prior.as_ref(), Some(&report.report_id));
                req.output = JobOutput::Render;
                req.expected_report_id = prior.take();
                assert!(matches!(
                    engine.bound_output(&req, &digest, None)?,
                    JobReplyV2::Analyzed { .. }
                ));
                assert!(!req.directory.exists());
            } else {
                prior = Some(report.report_id.clone());
            }
        }
    }
    Ok(())
}

#[test]
fn fixed_paper_distinguishes_missing_bars_clipped_bars_margin_and_padding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    let input = root.path().join("design");
    let design = json!({"version":3,"width_mm":100,"height_mm":40,"samples":{"side":"B"},
    "objects":[
        {"kind":"code128","x":5,"y":3,"width":35,"height":16,"text":"ABC123","font_mm":4,
            "stroke_mm":0.5,"style":{"background":"white","horizontal":"center"}},
        {"kind":"text","variable":true,"x":0,"y":0,"width":4,"height":3,
            "text":"{{side}}","font_mm":2,"stroke_mm":0.5}
    ]});
    fs::write(&input, serde_json::to_vec(&design)?)?;
    // The artwork spans x=[40,320), the body [79,281), the margin ends at 301.
    for (mm, body, consent) in [
        (8., BodyStatus::Missing, Consent::MissingBarcodes),
        (25., BodyStatus::Damaged, Consent::DamagedBarcodes),
        (36., BodyStatus::Intact, Consent::Warnings),
        (38., BodyStatus::Intact, Consent::NoWarnings),
    ] {
        let d = tempfile::tempdir_in(root.path())?;
        let request = d.path().join("request");
        let directory = d.path().join("bind");
        let settings = labelize_printer_core::Settings {
            width_mm: mm,
            height_mm: 40.,
            dpmm: 8,
            output_dir: d.path().join("output"),
            job_policy: JobPolicy {
                paper: PaperMode::Fixed,
                clock_unix_ms: Some(0),
                declared_copies: false,
            },
            ..Default::default()
        };
        fs::write(
            &request,
            serde_json::to_vec(&json!({"input":input,"kind":"design","settings":settings,
                "template":{"language":"zpl","values":{"side":"B"}}}))?,
        )?;
        engine.call(
            Operation::BindDesignV1 {
                request,
                directory: directory.clone(),
            },
            None,
        )?;
        let digest = JobReportV2::input_digest(&fs::read(directory.join(TEMPLATE_MAP))?);
        let req = JobRequestV2 {
            input: directory.join(FILLED_JOB),
            directory: d.path().join("private"),
            kind: DocumentKind::Zpl,
            settings,
            output: JobOutput::Inspect,
            expected_report_id: None,
        };
        let check = engine.bound_output(&req, &digest, None)?;
        let report = check.report()?;
        let symbols = &report.coverage.as_ref().unwrap().pages[0];
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].body, body, "{mm}mm");
        assert_eq!(report.required_consent(), consent, "{mm}mm");
        assert!(!req.directory.exists());
        assert!(!req.settings.output_dir.exists());
    }
    Ok(())
}
