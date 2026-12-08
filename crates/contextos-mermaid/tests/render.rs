use contextos_mermaid::{MermanParser, RendersMermaid};

#[test]
fn render_produces_svg_for_a_well_formed_flowchart() -> Result<(), Box<dyn std::error::Error>> {
    let parser = MermanParser::new();
    let svg = parser
        .render("flowchart TD\n  A[Start] --> B[End]\n")
        .map_err(|diagnostics| format!("{diagnostics:?}"))?;
    let svg = String::from_utf8(svg)?;

    assert!(svg.trim_start().starts_with("<svg"), "{svg}");
    assert!(!svg.contains("<script"), "{svg}");
    assert!(!svg.contains("<foreignObject"), "{svg}");
    Ok(())
}

#[test]
fn render_returns_diagnostics_instead_of_an_svg_for_invalid_source() {
    let parser = MermanParser::new();
    let result = parser.render("flowchart TD\n  A[Start] -->\n");

    assert!(
        matches!(&result, Err(diagnostics) if diagnostics.len() == 1),
        "{result:?}"
    );
    if let Err(diagnostics) = result {
        assert_eq!(diagnostics[0].code, "mermaid/diagram-parse");
    }
}

#[test]
fn render_ignores_a_diagram_directive_that_tries_to_re_enable_html_labels() -> Result<(), Box<dyn std::error::Error>> {
    let parser = MermanParser::new();
    let source = "%%{init: {\"flowchart\": {\"htmlLabels\": true}}}%%\nflowchart TD\n  A[Start] --> B[End]\n";

    let svg = parser
        .render(source)
        .map_err(|diagnostics| format!("{diagnostics:?}"))?;
    let svg = String::from_utf8(svg)?;

    assert!(!svg.contains("<foreignObject"), "{svg}");
    Ok(())
}

#[test]
fn render_rejects_oversized_source_before_parsing_or_layout() {
    let parser = MermanParser::new();
    let oversized = "x".repeat(2 * 1024 * 1024 + 1);

    let result = parser.render(&oversized);

    assert!(
        matches!(&result, Err(diagnostics) if diagnostics.len() == 1),
        "{result:?}"
    );
    if let Err(diagnostics) = result {
        assert_eq!(diagnostics[0].code, "mermaid/resource-limit");
    }
}

#[test]
fn render_is_deterministic_across_repeated_calls() -> Result<(), Box<dyn std::error::Error>> {
    let parser = MermanParser::new();
    let source = "flowchart TD\n  A[Start] --> B{Decision}\n  B -->|Yes| C[End]\n  B -->|No| A\n";

    let first = parser
        .render(source)
        .map_err(|diagnostics| format!("{diagnostics:?}"))?;
    let second = parser
        .render(source)
        .map_err(|diagnostics| format!("{diagnostics:?}"))?;

    assert_eq!(first, second);
    Ok(())
}

#[test]
fn render_produces_svg_for_diagram_types_beyond_flowcharts() -> Result<(), Box<dyn std::error::Error>> {
    let parser = MermanParser::new();
    let sources = [
        (
            "sequence",
            "sequenceDiagram\n  Alice->>Bob: Hello\n  Bob-->>Alice: Hi\n",
        ),
        ("class", "classDiagram\n  Animal <|-- Duck\n"),
        ("state", "stateDiagram-v2\n  [*] --> Still\n  Still --> [*]\n"),
        ("er", "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n"),
        (
            "gantt",
            "gantt\n  dateFormat YYYY-MM-DD\n  section A\n  Task :a1, 2026-01-01, 3d\n",
        ),
        ("pie", "pie title Pets\n  \"Dogs\" : 3\n  \"Cats\" : 2\n"),
        ("mindmap", "mindmap\n  root((Root))\n    Child A\n    Child B\n"),
    ];

    for (kind, source) in sources {
        let svg = parser
            .render(source)
            .map_err(|diagnostics| format!("{kind}: {diagnostics:?}"))?;
        let svg = String::from_utf8(svg)?;
        assert!(svg.trim_start().starts_with("<svg"), "{kind}: {svg}");
        assert!(!svg.contains("<foreignObject"), "{kind}: {svg}");
        assert!(!svg.contains("<script"), "{kind}: {svg}");
    }
    Ok(())
}

#[test]
fn render_keeps_mindmap_labels_as_svg_text_without_embedded_html() -> Result<(), Box<dyn std::error::Error>> {
    let parser = MermanParser::new();
    let svg = parser
        .render("mindmap\n  root((Root))\n    Child A\n    Child B\n")
        .map_err(|diagnostics| format!("{diagnostics:?}"))?;
    let svg = String::from_utf8(svg)?;

    assert!(!svg.contains("<foreignObject"), "{svg}");
    assert!(!svg.contains("http://www.w3.org/1999/xhtml"), "{svg}");
    for label in ["Root", "Child A", "Child B"] {
        assert!(svg.contains(label), "missing label {label}: {svg}");
    }
    Ok(())
}
