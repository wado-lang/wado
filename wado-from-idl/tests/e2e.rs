//! E2E tests for wado-from-idl

use wado_from_idl::{Transformer, WadoCodeGenerator, WadoModule};
use wit_parser::Resolve;

fn parse_wit_and_generate(wit: &str) -> String {
    let mut resolve = Resolve::default();
    resolve
        .push_str("<test>", wit)
        .expect("Failed to parse WIT");

    let transformer = Transformer::new(&resolve);
    let mut generator = WadoCodeGenerator::new();

    let mut output = String::new();
    for (iface_id, _) in &resolve.interfaces {
        let module = transformer
            .transform_interface(iface_id)
            .expect("Failed to transform interface");
        output.push_str(&generator.generate(&module));
    }
    output
}

#[test]
fn test_simple_function() {
    let wit = r"
package test:example@0.1.0;

interface greet {
    hello: func(name: string) -> string;
}
";

    let output = parse_wit_and_generate(wit);

    assert!(output.contains("pub interface Greet {"));
    assert!(output.contains("fn hello(name: String) -> String;"));
    assert!(output.contains(r#"#[cm("test:example/greet@0.1.0")]"#));
}

#[test]
fn test_record_type() {
    let wit = r"
package test:example@0.1.0;

interface types {
    record point {
        x: s32,
        y: s32,
    }
}
";

    let output = parse_wit_and_generate(wit);

    assert!(output.contains("pub struct Point {"));
    assert!(output.contains("x: i32,"));
    assert!(output.contains("y: i32,"));
}

#[test]
fn test_enum_type() {
    let wit = r"
package test:example@0.1.0;

interface types {
    enum color {
        red,
        green,
        blue,
    }
}
";

    let output = parse_wit_and_generate(wit);

    assert!(output.contains("pub enum Color {"));
    assert!(output.contains("Red,"));
    assert!(output.contains("Green,"));
    assert!(output.contains("Blue,"));
}

#[test]
fn test_option_and_result_types() {
    let wit = r"
package test:example@0.1.0;

interface api {
    get-value: func(key: string) -> option<string>;
    parse: func(input: string) -> result<u32, string>;
}
";

    let output = parse_wit_and_generate(wit);

    assert!(output.contains("fn get_value(key: String) -> Option<String>;"));
    assert!(output.contains("fn parse(input: String) -> Result<u32, String>;"));
}

#[test]
fn test_generated_attribute_header() {
    // The generator must emit `#![generated(...)]` metadata in the header
    // (with `by` and a `sources = [...]` array literal) instead of comments.
    let wit = r"
package test:example@0.1.0;

interface greet {
    hello: func(name: string) -> string;
}
";

    let mut resolve = Resolve::default();
    resolve
        .push_str("greet.wit", wit)
        .expect("Failed to parse WIT");

    let transformer = Transformer::new(&resolve);
    let mut generator = WadoCodeGenerator::new();

    let iface_id = resolve.interfaces.iter().next().expect("no interface").0;
    let mut module: WadoModule = transformer
        .transform_interface(iface_id)
        .expect("Failed to transform interface");
    module.source_files = vec!["a.wit".to_string(), "b.wit".to_string()];

    let output = generator.generate(&module);

    // Must be on the very first line so the Wado parser accepts it as an inner attribute.
    let first_line = output.lines().next().expect("empty output");
    assert_eq!(
        first_line,
        r#"#![generated(by = "wado-from-idl", sources = ["a.wit", "b.wit"])]"#
    );
    // No legacy comment header
    assert!(!output.contains("// This file is auto-generated"));
    assert!(!output.contains("// Source files:"));
}

#[test]
fn test_resource_type() {
    let wit = r"
package test:example@0.1.0;

interface storage {
    resource file {
        read: func(len: u32) -> list<u8>;
        write: func(data: list<u8>);
    }
}
";

    let output = parse_wit_and_generate(wit);

    assert!(output.contains("pub resource File {"));
    assert!(output.contains("fn read(&self, len: u32) -> ByteList;"));
    assert!(output.contains("use { ListView } from \"core:linear\";"));
    assert!(output.contains("fn write(&self, data: &ListView<u8>);"));
}

#[test]
fn a_world_uses_the_types_its_functions_name() {
    let wit = r"
package test:example@0.1.0;

interface types {
    record message {
        bytes: list<u8>,
    }
}

world handler {
    use types.{message};
    export handle: func(m: message) -> message;
}
";
    let mut resolve = Resolve::default();
    let package = resolve
        .push_str("<test>", wit)
        .expect("Failed to parse WIT");
    let module = Transformer::new(&resolve)
        .transform_worlds(package)
        .expect("Failed to transform worlds");
    let output = WadoCodeGenerator::new().generate(&module);

    assert!(output.contains("use { Message } from "), "{output}");
}

/// An operation is a member, which a keyword may name; a world function and a
/// parameter are not.
#[test]
fn a_keyword_names_an_operation_and_is_escaped_elsewhere() {
    let wit = r"
package test:example@0.1.0;

interface ops {
    match: func(resume: u32) -> u32;
}

world w {
    export loop: func();
}
";
    assert!(
        parse_wit_and_generate(wit).contains("fn match(resume_: u32) -> u32;"),
        "{}",
        parse_wit_and_generate(wit)
    );
    let mut resolve = Resolve::default();
    let package = resolve.push_str("<test>", wit).expect("Failed to parse WIT");
    let module = Transformer::new(&resolve)
        .transform_worlds(package)
        .expect("Failed to transform worlds");
    let output = WadoCodeGenerator::new().generate(&module);
    assert!(output.contains("export fn loop_();"), "{output}");
}

#[test]
fn two_types_of_one_name_in_one_module_are_refused() {
    let wit = r"
package test:example@0.1.0;

interface left {
    record message { value: u32 }
}

interface right {
    record message { value: string }
}

world first {
    use left.{message};
    export handle: func(m: message);
}

world second {
    use right.{message};
    export handle: func(m: message);
}
";
    let mut resolve = Resolve::default();
    let package = resolve
        .push_str("<test>", wit)
        .expect("Failed to parse WIT");
    let error = Transformer::new(&resolve)
        .transform_worlds(package)
        .expect_err("one module cannot import two types as `Message`");

    assert!(format!("{error:#}").contains("`Message`"), "{error:#}");
}
