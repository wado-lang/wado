//! Renders a [`DocModule`] as Markdown, unformatted.

use std::fmt::Write;

use crate::dom::{
    DocEffect, DocEnum, DocFlags, DocFunction, DocImplMembers, DocModule, DocPrimitiveType,
    DocResource, DocStruct, DocTrait, DocTraitImpl, DocVariant,
};

fn h(level: usize) -> &'static str {
    match level {
        1 => "#",
        2 => "##",
        3 => "###",
        4 => "####",
        5 => "#####",
        _ => "######",
    }
}

/// The page as headings with the doc comments under them. `h_offset` is how many
/// levels below `#` its title sits.
#[must_use]
pub fn render_markdown(doc: &DocModule, h_offset: usize) -> String {
    let h1 = h(1 + h_offset);
    let h2 = h(2 + h_offset);
    let h3 = h(3 + h_offset);
    let h4 = h(4 + h_offset);

    let mut out = format!("{h1} {}\n", doc.name);

    if let Some(ref module_doc) = doc.doc {
        out.push('\n');
        render_md_doc(&mut out, module_doc);
    }

    render_md_synopsis_section(&mut out, doc, h2);
    render_md_globals_section(&mut out, doc, h2, h3);
    render_md_functions_section(&mut out, doc, h2, h3);
    render_md_traits_section(&mut out, doc, h2, h3, h4);
    render_md_effects_section(&mut out, doc, h2, h3, h4);
    render_md_resources_section(&mut out, doc, h2, h3, h4);
    render_md_types_section(&mut out, doc, h2, h3);
    render_md_primitive_types_section(&mut out, doc, h2, h3, h4);
    render_md_structs_section(&mut out, doc, h2, h3, h4);
    render_md_variants_section(&mut out, doc, h2, h3, h4);
    render_md_enums_section(&mut out, doc, h2, h3, h4);
    render_md_flags_section(&mut out, doc, h2, h3, h4);

    out
}

fn render_md_synopsis_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.synopsis.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Synopsis").unwrap();
    for body in &doc.synopsis {
        writeln!(out, "\n```wado\n{body}\n```").unwrap();
    }
}

fn render_md_types_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str) {
    if doc.types.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Types").unwrap();
    let h4 = h(heading_level(h3) + 1);
    for t in &doc.types {
        writeln!(out, "\n{h3} `{}`", t.signature).unwrap();
        if let Some(ref d) = t.doc {
            out.push('\n');
            render_md_doc(out, d);
        }
        render_md_impl_members(out, &t.impls, h4);
    }
}

/// The constants, methods and trait impls a type's `impl` blocks declare.
fn render_md_impl_members(out: &mut String, impls: &DocImplMembers, h4: &str) {
    for m in impls.inherent() {
        render_md_function(out, m, h4);
    }
    for ti in &impls.trait_impls {
        writeln!(out, "\n{h4} `{}`", ti.signature).unwrap();
        let h5 = h(heading_level(h4) + 1);
        for m in &ti.methods {
            render_md_function(out, m, h5);
        }
    }
}

fn render_md_globals_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str) {
    if doc.globals.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Globals").unwrap();
    for g in &doc.globals {
        writeln!(out, "\n{h3} `{}`", g.signature).unwrap();
        if let Some(ref d) = g.doc {
            out.push('\n');
            render_md_doc(out, d);
        }
    }
}

fn render_md_flags_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.flags.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Flags").unwrap();
    for f in &doc.flags {
        render_md_flags(out, f, h3, h4);
    }
}

fn render_md_enums_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.enums.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Enums").unwrap();
    for e in &doc.enums {
        render_md_enum(out, e, h3, h4);
    }
}

fn render_md_effects_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.effects.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Effects").unwrap();
    for e in &doc.effects {
        render_md_effect(out, e, h3, h4);
    }
}

fn render_md_resources_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.resources.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Resources").unwrap();
    for r in &doc.resources {
        render_md_resource(out, r, h3, h4);
    }
}

fn render_md_traits_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.traits.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Traits").unwrap();
    for t in &doc.traits {
        render_md_trait(out, t, h3, h4);
    }
}

fn render_md_structs_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.structs.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Structs").unwrap();
    for s in &doc.structs {
        render_md_struct(out, s, h3, h4);
    }
}

fn render_md_primitive_types_section(
    out: &mut String,
    doc: &DocModule,
    h2: &str,
    h3: &str,
    h4: &str,
) {
    if doc.primitive_types.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Primitive Types").unwrap();
    for p in &doc.primitive_types {
        render_md_primitive_impl(out, p, h3, h4);
    }
}

fn render_md_primitive_impl(out: &mut String, p: &DocPrimitiveType, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", p.name).unwrap();
    if let Some(ref d) = p.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    render_md_impl_members(out, &p.impls, h4);
}

fn render_md_variants_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str, h4: &str) {
    if doc.variants.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Variants").unwrap();
    for v in &doc.variants {
        render_md_variant(out, v, h3, h4);
    }
}

fn render_md_functions_section(out: &mut String, doc: &DocModule, h2: &str, h3: &str) {
    if doc.functions.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Functions").unwrap();
    for f in &doc.functions {
        render_md_function(out, f, h3);
    }
}

fn render_md_trait(out: &mut String, t: &DocTrait, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", t.signature).unwrap();
    if let Some(ref d) = t.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    for assoc in &t.associated_types {
        render_md_entity(out, &assoc.signature, assoc.doc.as_deref(), h4);
    }
    for m in &t.methods {
        render_md_function(out, m, h4);
    }
}

fn render_md_struct(out: &mut String, s: &DocStruct, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", s.head()).unwrap();
    if let Some(ref d) = s.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    if s.fields.is_empty() && s.has_private_fields {
        writeln!(out, "\n_Fields are private._").unwrap();
    }
    for f in &s.fields {
        render_md_entity(out, &format!("{}: {}", f.name, f.ty), f.doc.as_deref(), h4);
    }
    render_md_impl_members(out, &s.impls, h4);
}

fn render_md_enum(out: &mut String, e: &DocEnum, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", e.head()).unwrap();
    if let Some(ref d) = e.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    for case in &e.cases {
        render_md_entity(out, &case.name, case.doc.as_deref(), h4);
    }
    render_md_impl_members(out, &e.impls, h4);
}

fn render_md_variant(out: &mut String, v: &DocVariant, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", v.signature).unwrap();
    if let Some(ref d) = v.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    for case in &v.cases {
        render_md_entity(out, &case.signature, case.doc.as_deref(), h4);
    }
    render_md_impl_members(out, &v.impls, h4);
}

fn render_md_flags(out: &mut String, f: &DocFlags, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", f.signature).unwrap();
    if let Some(ref d) = f.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    for member in &f.members {
        render_md_entity(out, &member.name, member.doc.as_deref(), h4);
    }
    render_md_impl_members(out, &f.impls, h4);
}

fn render_md_effect(out: &mut String, e: &DocEffect, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", e.signature).unwrap();
    if let Some(ref d) = e.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    for m in &e.methods {
        render_md_function(out, m, h4);
    }
}

fn render_md_resource(out: &mut String, r: &DocResource, h3: &str, h4: &str) {
    writeln!(out, "\n{h3} `{}`", r.signature).unwrap();
    if let Some(ref d) = r.doc {
        out.push('\n');
        render_md_doc(out, d);
    }
    for m in &r.operations {
        render_md_function(out, m, h4);
    }
    render_md_impl_members(out, &r.impls, h4);
}

fn render_md_entity(out: &mut String, sig: &str, doc: Option<&str>, h: &str) {
    render_md_member(out, sig, &[], &[], doc, h);
}

fn render_md_function(out: &mut String, f: &DocFunction, h: &str) {
    render_md_member(
        out,
        &f.signature,
        &f.attrs,
        &f.contracts,
        f.doc.as_deref(),
        h,
    );
}

/// `text` as a code span. Text holding a backtick would close a plain span
/// early, so the delimiter outruns the longest run inside and pads the ends.
fn code_span(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// A member's heading, the attributes its declaration carries, its `contract`
/// clauses, and its doc. The heading is one line, so the attributes go on a
/// line of their own under it, and the clauses in a list, one item each.
fn render_md_member(
    out: &mut String,
    sig: &str,
    attrs: &[String],
    contracts: &[String],
    doc: Option<&str>,
    h: &str,
) {
    writeln!(out, "\n{h} {}", code_span(sig)).unwrap();
    if !attrs.is_empty() {
        let rendered: Vec<String> = attrs.iter().map(|a| code_span(a)).collect();
        writeln!(out, "\n{}", rendered.join(" ")).unwrap();
    }
    if !contracts.is_empty() {
        out.push('\n');
        for clause in contracts {
            writeln!(out, "- {}", code_span(clause)).unwrap();
        }
    }
    if let Some(d) = doc {
        out.push('\n');
        render_md_doc(out, d);
    }
}

fn heading_level(h: &str) -> usize {
    h.chars().take_while(|&c| c == '#').count()
}

fn render_md_doc(out: &mut String, doc: &str) {
    out.push_str(doc);
    out.push('\n');
}

/// The page as declarations in `wado` code blocks, without the items' doc
/// comments. `h_offset` is as in [`render_markdown`].
#[must_use]
pub fn render_simple(doc: &DocModule, h_offset: usize) -> String {
    let h1 = h(1 + h_offset);
    let h2 = h(2 + h_offset);

    let mut out = format!("{h1} {}\n", doc.name);

    if let Some(ref module_doc) = doc.doc {
        out.push('\n');
        out.push_str(module_doc);
        out.push('\n');
    }

    render_md_synopsis_section(&mut out, doc, h2);
    render_simple_globals_section(&mut out, doc, h2);
    render_simple_functions_section(&mut out, doc, h2);
    render_simple_traits_section(&mut out, doc, h2);
    render_simple_effects_section(&mut out, doc, h2);
    render_simple_resources_section(&mut out, doc, h2);
    render_simple_types_section(&mut out, doc, h2);
    render_simple_primitive_types_section(&mut out, doc, h2);
    render_simple_structs_section(&mut out, doc, h2);
    render_simple_variants_section(&mut out, doc, h2);
    render_simple_enums_section(&mut out, doc, h2);
    render_simple_flags_section(&mut out, doc, h2);

    out
}

fn render_simple_types_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.types.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Types\n\n```wado").unwrap();
    for t in &doc.types {
        writeln!(out, "{};", t.signature).unwrap();
        render_simple_impls(out, &t.name, &t.impls);
    }
    out.push_str("```\n");
}

/// A type's `impl` blocks: the inherent one, where it declares anything, then
/// each trait impl.
fn render_simple_impls(out: &mut String, name: &str, impls: &DocImplMembers) {
    if impls.inherent().next().is_some() {
        out.push('\n');
        render_simple_impl_block(out, &format!("impl {name}"), impls.inherent());
    }
    render_simple_trait_impls(out, &impls.trait_impls);
}

fn render_simple_trait_impls(out: &mut String, trait_impls: &[DocTraitImpl]) {
    for ti in trait_impls {
        out.push('\n');
        render_simple_impl_block(out, &ti.signature, &ti.methods);
    }
}

fn render_simple_impl_block<'a>(
    out: &mut String,
    head: &str,
    members: impl IntoIterator<Item = &'a DocFunction>,
) {
    writeln!(out, "{head} {{").unwrap();
    for m in members {
        write_simple_decl(out, m, "    ");
    }
    out.push_str("}\n");
}

fn render_simple_globals_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.globals.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Globals\n\n```wado").unwrap();
    for g in &doc.globals {
        writeln!(out, "{};", g.signature).unwrap();
    }
    out.push_str("```\n");
}

fn render_simple_flags_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.flags.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Flags").unwrap();
    for f in &doc.flags {
        writeln!(out, "\n```wado\n{} {{", f.signature).unwrap();
        for member in &f.members {
            writeln!(out, "    {},", member.name).unwrap();
        }
        out.push_str("}\n");
        render_simple_impls(out, &f.name, &f.impls);
        out.push_str("```\n");
    }
}

fn render_simple_enums_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.enums.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Enums").unwrap();
    for e in &doc.enums {
        writeln!(out, "\n```wado\n{} {{", e.head()).unwrap();
        for case in &e.cases {
            writeln!(out, "    {},", case.name).unwrap();
        }
        out.push_str("}\n");
        render_simple_impls(out, &e.name, &e.impls);
        out.push_str("```\n");
    }
}

fn render_simple_effects_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.effects.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Effects").unwrap();
    for e in &doc.effects {
        writeln!(out, "\n```wado\n{} {{", e.signature).unwrap();
        for m in &e.methods {
            write_simple_decl(out, m, "    ");
        }
        out.push_str("}\n```\n");
    }
}

fn render_simple_resources_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.resources.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Resources").unwrap();
    for r in &doc.resources {
        out.push_str("\n```wado\n");
        if r.operations.is_empty() {
            writeln!(out, "{};", r.signature).unwrap();
        } else {
            writeln!(out, "{} {{", r.signature).unwrap();
            for m in &r.operations {
                write_simple_decl(out, m, "    ");
            }
            out.push_str("}\n");
        }
        render_simple_impls(out, &r.name, &r.impls);
        out.push_str("```\n");
    }
}

fn render_simple_traits_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.traits.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Traits\n\n```wado").unwrap();
    for (i, t) in doc.traits.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        writeln!(out, "{} {{", t.signature).unwrap();
        for assoc in &t.associated_types {
            writeln!(out, "    {};", assoc.signature).unwrap();
        }
        for m in &t.methods {
            write_simple_decl(out, m, "    ");
        }
        out.push_str("}\n");
    }
    out.push_str("```\n");
}

fn render_simple_structs_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.structs.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Structs").unwrap();
    for s in &doc.structs {
        out.push_str("\n```wado\n");
        render_simple_struct(out, s);
        render_simple_impls(out, &s.name, &s.impls);
        out.push_str("```\n");
    }
}

fn render_simple_primitive_types_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.primitive_types.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Primitive Types").unwrap();
    for p in &doc.primitive_types {
        out.push_str("\n```wado\n");
        render_simple_impl_block(out, &format!("impl {}", p.name), p.impls.inherent());
        render_simple_trait_impls(out, &p.impls.trait_impls);
        out.push_str("```\n");
    }
}

fn render_simple_variants_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.variants.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Variants").unwrap();
    for v in &doc.variants {
        writeln!(out, "\n```wado\n{} {{", v.signature).unwrap();
        for case in &v.cases {
            writeln!(out, "    {},", case.signature).unwrap();
        }
        out.push_str("}\n");
        render_simple_impls(out, &v.name, &v.impls);
        out.push_str("```\n");
    }
}

fn render_simple_functions_section(out: &mut String, doc: &DocModule, h2: &str) {
    if doc.functions.is_empty() {
        return;
    }
    writeln!(out, "\n{h2} Functions\n\n```wado").unwrap();
    for f in &doc.functions {
        write_simple_decl(out, f, "");
    }
    out.push_str("```\n");
}

/// A function declaration as source: its signature, then each `contract`
/// clause on a line of its own, as the formatter writes them.
fn write_simple_decl(out: &mut String, f: &DocFunction, indent: &str) {
    write!(out, "{indent}{}", f.signature).unwrap();
    for clause in &f.contracts {
        write!(out, "\n{indent}    {clause}").unwrap();
    }
    out.push_str(";\n");
}

/// Render a struct in simple format with fields on separate lines.
fn render_simple_struct(out: &mut String, s: &DocStruct) {
    let prefix = s.head();

    if s.fields.is_empty() && !s.has_private_fields {
        // No fields at all: `pub struct Foo {}`
        writeln!(out, "{prefix} {{}}").unwrap();
    } else {
        writeln!(out, "{prefix} {{").unwrap();
        for f in &s.fields {
            writeln!(out, "    {}: {},", f.name, f.ty).unwrap();
        }
        if s.has_private_fields {
            out.push_str("    ..\n");
        }
        out.push_str("}\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{DocField, DocModule};

    fn function(signature: &str) -> DocFunction {
        DocFunction {
            name: "f".to_string(),
            signature: signature.to_string(),
            attrs: Vec::new(),
            contracts: Vec::new(),
            doc: None,
        }
    }

    fn module() -> DocModule {
        DocModule {
            name: "demo".to_string(),
            doc: Some("Demo.".to_string()),
            synopsis: vec!["f(2);".to_string()],
            traits: Vec::new(),
            structs: vec![DocStruct {
                name: "Limit".to_string(),
                signature: "pub struct Limit { pub max: i32, .. }".to_string(),
                doc: Some("A limit.".to_string()),
                fields: vec![DocField {
                    name: "max".to_string(),
                    ty: "i32".to_string(),
                    doc: Some("The most.".to_string()),
                }],
                has_private_fields: true,
                impls: DocImplMembers {
                    constants: Vec::new(),
                    methods: vec![function("pub fn get(&self) -> i32")],
                    trait_impls: vec![DocTraitImpl {
                        signature: "impl Shown for Limit".to_string(),
                        methods: vec![function("fn shown(&self)")],
                    }],
                },
            }],
            types: Vec::new(),
            globals: Vec::new(),
            enums: Vec::new(),
            variants: Vec::new(),
            flags: Vec::new(),
            effects: Vec::new(),
            resources: Vec::new(),
            functions: vec![DocFunction {
                attrs: vec!["#[must_use]".to_string()],
                contracts: vec!["contract n > 0".to_string()],
                doc: Some("Halves.".to_string()),
                ..function("pub fn f(n: i32)")
            }],
            primitive_types: Vec::new(),
        }
    }

    #[test]
    fn markdown_is_headings_over_doc_comments() {
        assert_eq!(
            render_markdown(&module(), 1),
            "## demo\n\nDemo.\n\n### Synopsis\n\n```wado\nf(2);\n```\n\n\
             ### Functions\n\n#### `pub fn f(n: i32)`\n\n`#[must_use]`\n\n- `contract n > 0`\n\nHalves.\n\n\
             ### Structs\n\n#### `pub struct Limit`\n\nA limit.\n\n\
             ##### `max: i32`\n\nThe most.\n\n\
             ##### `pub fn get(&self) -> i32`\n\n\
             ##### `impl Shown for Limit`\n\n###### `fn shown(&self)`\n"
        );
    }

    #[test]
    fn simple_is_declarations() {
        assert_eq!(
            render_simple(&module(), 0),
            "# demo\n\nDemo.\n\n## Synopsis\n\n```wado\nf(2);\n```\n\n\
             ## Functions\n\n```wado\npub fn f(n: i32)\n    contract n > 0;\n```\n\n\
             ## Structs\n\n```wado\npub struct Limit {\n    max: i32,\n    ..\n}\n\n\
             impl Limit {\n    pub fn get(&self) -> i32;\n}\n\n\
             impl Shown for Limit {\n    fn shown(&self);\n}\n```\n"
        );
    }

    #[test]
    fn a_code_span_outruns_the_backticks_inside() {
        assert_eq!(code_span("a"), "`a`");
        assert_eq!(code_span("a`b"), "``a`b``");
        assert_eq!(code_span("``a"), "``` ``a ```");
    }
}
