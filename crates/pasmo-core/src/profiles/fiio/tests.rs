use super::super::{ImportError, import, parse, text};
use super::{ControlExportError, read_tree};
use crate::{Band, Profile, Shape::*};

const CONTROL: &str = include_str!("../../testdata/edition-xs-control.xml");
const DSP: &str = include_str!("../../testdata/k19-audio-vault.xml");
const APO: &str = include_str!("../../testdata/edition-xs-apo.txt");

fn edition_xs() -> Profile {
    // AutoEq's measured Edition XS curve; provenance and license are in testdata.
    Profile {
        preamp: -48,
        bands: [
            (105, 58, 70, LowShelf),
            (87, -28, 33, Peak),
            (1896, 40, 192, Peak),
            (2896, -37, 311, Peak),
            (1420, 13, 389, Peak),
            (10000, -58, 70, HighShelf),
            (5585, 17, 600, Peak),
            (70, -4, 212, Peak),
            (111, 4, 164, Peak),
            (927, -9, 600, Peak),
        ]
        .into_iter()
        .map(|(hz, gain, q, shape)| Band { hz, gain, q, shape })
        .collect(),
    }
}

#[test]
fn control_copy_and_indexed_edit_preserve_other_bytes() {
    let input = format!("\u{feff}{}", CONTROL.replace('\n', "\r\n"));
    let imported = import(input.as_bytes()).unwrap();
    let mut expected = edition_xs();
    assert_eq!(imported.profile, expected);
    let control = imported.control.unwrap();
    assert_eq!(
        control.export(&imported.profile, None).unwrap(),
        input.as_bytes()
    );

    let mut changed = imported.profile;
    changed.bands[0].gain = 57;
    expected.bands[0].gain = 57;
    let output = control.export(&changed, None).unwrap();
    assert_eq!(output, input.replace(" +5.800 ", " 5.7 ").into_bytes());
    assert_eq!(parse(&output).unwrap(), expected);

    let with_reference = input.replace(" +5.800 ", " +5.&#56;00 ");
    let imported = import(with_reference.as_bytes()).unwrap();
    let control = imported.control.unwrap();
    assert_eq!(
        control.export(&imported.profile, None).unwrap(),
        with_reference.as_bytes()
    );
    assert_eq!(
        control.export(&changed, None),
        Err(ControlExportError::AmbiguousField)
    );
}

#[test]
fn control_rename_is_explicit_and_counts_utf8_bytes() {
    let imported = import(CONTROL.as_bytes()).unwrap();
    let control = imported.control.unwrap();
    assert_eq!(control.name(), " Łódź & <A> \"Q\" 'é' ");
    assert_eq!(
        control.description(),
        " HIFIMAN Edition XS & a measured curve for <A> \"Q\" 'é'. "
    );
    let name = " Łódź & <A> \"Q\" 'é' · Edition XS ";
    let output = control.export(&imported.profile, Some(name)).unwrap();
    assert_eq!(
        output,
        CONTROL
            .replace(
                " Łódź &amp; &lt;A&gt; &quot;Q&quot; &apos;&#xE9;&apos; ",
                " Łódź &amp; &lt;A&gt; &quot;Q&quot; &apos;é&apos; · Edition XS ",
            )
            .into_bytes()
    );
    let reimported = import(&output).unwrap();
    assert_eq!(reimported.control.unwrap().name(), name);
    let boundary = "Ł".repeat(128);
    let output = control.export(&imported.profile, Some(&boundary)).unwrap();
    assert_eq!(import(&output).unwrap().control.unwrap().name(), boundary);
    assert_eq!(
        control.export(&imported.profile, Some(&(boundary.clone() + "a"))),
        Err(ControlExportError::NameTooLong)
    );
    assert_eq!(
        control.export(&imported.profile, Some("Edition\0XS")),
        Err(ControlExportError::InvalidName)
    );

    let original_name = CONTROL.replace(
        " Łódź &amp; &lt;A&gt; &quot;Q&quot; &apos;&#xE9;&apos; ",
        &"Ł".repeat(129),
    );
    let long = import(original_name.as_bytes()).unwrap();
    assert_eq!(
        long.control.unwrap().export(&long.profile, None).unwrap(),
        original_name.as_bytes()
    );

    let empty = CONTROL.replace(
        "<styleName> Łódź &amp; &lt;A&gt; &quot;Q&quot; &apos;&#xE9;&apos; </styleName>",
        "<styleName xml:lang='pl' />",
    );
    let empty_source = import(empty.as_bytes()).unwrap().control.unwrap();
    let renamed = empty_source
        .export(&imported.profile, Some("XS & EQ"))
        .unwrap();
    assert_eq!(
        renamed,
        empty
            .replace(
                "<styleName xml:lang='pl' />",
                "<styleName xml:lang='pl' >XS &amp; EQ</styleName>"
            )
            .as_bytes()
    );
}

#[test]
fn namespace_foreign_roots_are_not_fiio_fields() {
    let default = CONTROL.replace("<FiiO_DSP ", "<FiiO_DSP xmlns='urn:fixture:foreign' ");
    let prefixed = CONTROL
        .replace("<FiiO_DSP ", "<x:FiiO_DSP xmlns:x='urn:fixture:foreign' ")
        .replace("</FiiO_DSP>", "</x:FiiO_DSP>");
    for input in [default, prefixed] {
        assert!(matches!(
            import(input.as_bytes()),
            Err(ImportError::UnknownXml)
        ));
    }
}

#[test]
fn namespace_default_does_not_apply_to_bare_attributes() {
    let input = CONTROL.replace(
        "<FiiO_DSP ",
        "<FiiO_DSP xmlns='urn:fixture:language' xmlns:x='urn:fixture:language' lang='pl' x:lang='de' ",
    );
    let root = read_tree(&input, &input).unwrap();
    assert_eq!(root.attr("lang"), "pl");
    assert_eq!(root.attr("x:lang"), "de");
    assert_eq!(root.attr("xml:lang"), "en");
    assert_eq!(root.attr("xmlns"), "urn:fixture:language");
    assert_eq!(root.attr("xmlns:x"), "urn:fixture:language");
}

#[test]
fn namespace_prefixed_index_does_not_stand_in_for_bare_index() {
    let input = CONTROL.replace(
        "<eq index=\"0\">",
        "<eq xmlns:x='urn:fixture:foreign' x:index='9' index=\"0\">",
    );
    assert_eq!(parse(input.as_bytes()).unwrap(), edition_xs());
    let without_index = input.replace("x:index='9' index=\"0\"", "x:index='0'");
    assert!(matches!(
        import(without_index.as_bytes()),
        Err(ImportError::Xml(_))
    ));
}

#[test]
fn namespace_duplicates_compare_expanded_names_and_raw_declarations() {
    let distinct = CONTROL.replace(
        "<FiiO_DSP ",
        "<FiiO_DSP xmlns:x='urn:fixture:a' xmlns:y='urn:fixture:b' x:lang='pl' y:lang='de' ",
    );
    assert_eq!(parse(distinct.as_bytes()).unwrap(), edition_xs());

    for input in [
        distinct.replace("urn:fixture:b", "urn:fixture:a"),
        distinct.replace("y:lang='de'", "x:lang='de'"),
        distinct.replace(
            "xmlns:x='urn:fixture:a'",
            "xmlns:x='urn:fixture:a' xmlns:x='urn:fixture:c'",
        ),
    ] {
        assert!(matches!(import(input.as_bytes()), Err(ImportError::Xml(_))));
    }
}

#[test]
fn namespace_empty_element_scope_applies_to_that_event_only() {
    let (begin, rest) = CONTROL.split_once("<styleName>").unwrap();
    let (_, end) = rest.split_once("</styleName>").unwrap();
    let input = format!(
        "{begin}<styleName xmlns='urn:fixture:foreign' xmlns:x='urn:fixture:foreign' x:lang='pl' />{end}"
    );
    let root = read_tree(&input, &input).unwrap();
    let [_, name, description] = root.children.as_slice() else {
        panic!("expected EQ module, name and description");
    };
    assert!(name.empty);
    assert_eq!(name.tag, "");
    assert_eq!(name.attr("x:lang"), "pl");
    assert_eq!(description.tag, "description");

    for unbound in [
        CONTROL
            .replace("<styleName>", "<x:styleName>")
            .replace("</styleName>", "</x:styleName>"),
        CONTROL.replace("<styleName>", "<styleName x:lang='pl'>"),
        input.replace("<description>", "<description x:lang='pl'>"),
    ] {
        assert!(read_tree(&unbound, &unbound).is_err());
    }
}

#[test]
fn layout_and_version_do_not_substitute_for_each_other() {
    assert!(matches!(import(DSP.as_bytes()), Err(ImportError::Dsp)));
    for conflict in [
        DSP.replace("version=\"1.0\">", "version=\"0.0.1\">"),
        CONTROL.replace("version=\"0.0.1\"", "version=\"1.0\""),
        DSP.replace(
            "<param name=\"eqIsPass\">0</param>",
            "<param name=\"masterGain\">0</param>",
        ),
        DSP.replace(
            "<param name=\"depth\">15</param>",
            "<param name=\"frequency\">15</param>",
        ),
    ] {
        assert!(matches!(
            import(conflict.as_bytes()),
            Err(ImportError::Xml(_))
        ));
    }
    let unknown = CONTROL.replace("version=\"0.0.1\"", "version=\"3.0\"");
    assert!(matches!(
        import(unknown.as_bytes()),
        Err(ImportError::UnknownXml)
    ));
}

#[test]
fn control_rejects_bad_structure_and_nonrepresentable_values() {
    let variants = [
        ("index=\"0\"", "index=\"1\""),
        ("index=\"0\"", "index=\"10\""),
        ("index=\"0\"", "index=\"+0\""),
        ("<eq index=\"0\">", "<eq index=\"0\"xml:lang=\"en\">"),
        ("<eq index=\"0\">", "<eq index=\"0\" bad=\"<\">"),
        ("name=\"type\">1", "name=\"type\">7"),
        ("name=\"freq\">105", "name=\"frequency\">105"),
        ("<eqList>", "<eqList bogus=\"&invalid;\">"),
        ("&amp;", "&#x1F;"),
        ("&amp;", "&missing;"),
        ("&amp;", "&bad"),
        ("&amp;", "]]>"),
        (
            "encoding=\"UTF-8\" standalone",
            "encoding=\"UTF-8\"standalone",
        ),
        (
            "<FiiO_DSP",
            "<!DOCTYPE FiiO_DSP [<!ENTITY x 'test'>]><FiiO_DSP",
        ),
    ];
    for (from, to) in variants {
        assert!(CONTROL.contains(from), "fixture no longer contains {from}");
        let input = CONTROL.replacen(from, to, 1);
        assert!(
            matches!(import(input.as_bytes()), Err(ImportError::Xml(_))),
            "accepted {to}"
        );
    }
    for invalid in ["5.800000000000000001", "NaN", "3276.8", "5.75"] {
        let input = CONTROL.replace("+5.800", invalid);
        assert!(
            matches!(import(input.as_bytes()), Err(ImportError::XmlNumber)),
            "accepted {invalid}"
        );
    }
    let misplaced_list = CONTROL
        .replace("<eqList>", "<wrapper><eqList>")
        .replace("</eqList>", "</eqList></wrapper>");
    assert!(matches!(
        import(misplaced_list.as_bytes()),
        Err(ImportError::Xml(_))
    ));
    for (from, to) in [
        ("name=\"freq\">105", "name=\"freq\">105.5"),
        ("name=\"freq\">105", "name=\"freq\">4294967296"),
        ("name=\"freq\">105", "name=\"freq\">0"),
        ("name=\"q\">0.70", "name=\"q\">0"),
    ] {
        let input = CONTROL.replacen(from, to, 1);
        assert!(
            matches!(import(input.as_bytes()), Err(ImportError::XmlNumber)),
            "accepted {to}"
        );
    }
    let invalid_utf8 = CONTROL
        .as_bytes()
        .iter()
        .copied()
        .chain([0xff])
        .collect::<Vec<_>>();
    assert!(matches!(import(&invalid_utf8), Err(ImportError::Encoding)));
}

#[test]
fn control_enforces_file_and_record_boundaries() {
    const LIMIT: usize = 1_048_576;
    let mut exact = format!("\u{feff}{CONTROL}").into_bytes();
    exact.resize(LIMIT, b' ');
    let imported = import(&exact).unwrap();
    let control = imported.control.unwrap();
    assert_eq!(control.export(&imported.profile, None).unwrap(), exact);
    assert_eq!(
        control.export(&imported.profile, Some(&"Ł".repeat(128))),
        Err(ControlExportError::TooLarge)
    );
    exact.push(b' ');
    assert!(matches!(import(&exact), Err(ImportError::TooLarge)));

    let (begin, rest) = CONTROL.split_once("<eqList>").unwrap();
    let (bands, end) = rest.split_once("</eqList>").unwrap();
    let band = bands
        .lines()
        .find(|line| line.contains("<eq index=\"0\">"))
        .unwrap();
    for count in [0, 1, 128, 129] {
        let records = (0..count)
            .map(|i| band.replace("index=\"0\"", &format!("index=\"{i}\"")))
            .collect::<String>();
        let result = import(format!("{begin}<eqList>{records}</eqList>{end}").as_bytes());
        match count {
            1 | 128 => assert_eq!(result.unwrap().profile.bands.len(), count),
            _ => assert!(
                matches!(result, Err(ImportError::Xml(_))),
                "accepted {count} bands"
            ),
        }
    }
}

#[test]
fn source_xml_keeps_original_model_when_new_filter_type_is_exported() {
    let source = CONTROL.replace("model=\"FIIO BTR17\"", "model=\"FIIO BTR13\"");
    let imported = import(source.as_bytes()).unwrap();
    let control = imported.control.unwrap();
    assert_eq!(control.model(), "FIIO BTR13");
    let mut changed = imported.profile;
    changed.bands[1].shape = AllPass;
    let output = control.export(&changed, None).unwrap();
    let output_text = std::str::from_utf8(&output).unwrap();
    assert!(output_text.contains("model=\"FIIO BTR13\""));
    assert!(output_text.contains("<param name=\"type\">6</param>"));
    assert_eq!(parse(&output).unwrap(), changed);
}

#[test]
fn autoeq_text_conversion_keeps_the_curve_without_an_xml_source() {
    // The pinned AutoEq result is independent of the XML writer.
    let imported = import(APO.as_bytes()).unwrap();
    let expected = edition_xs();
    assert_eq!(imported.profile, expected);
    assert!(imported.control.is_none());
    assert_eq!(parse(text(&imported.profile).as_bytes()).unwrap(), expected);
}
