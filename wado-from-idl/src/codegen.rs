//! Wado code generation

use std::fmt::Write;

use wado_compiler::attribute::COMPILER_ITEM;
use wado_compiler::compiler_item::CompilerItem;
use wado_compiler::kiln::request_adapter::KILN_TYPES_INTERFACE;

use crate::ir::{
    WadoConstant, WadoEnum, WadoFlags, WadoFunction, WadoInterface, WadoModule, WadoParam,
    WadoResource, WadoStruct, WadoType, WadoTypeDef, WadoVariant, WadoWorld, WadoWorldExport,
    WadoWorldExportFn, WadoWorldExportInterface, WadoWorldImport,
};

/// The compiler item the type with the `#[cm("…")]` path `cm` is, if it is one:
/// a generated module takes no mark by hand.
fn compiler_item_of(cm: &str) -> Option<CompilerItem> {
    match cm.split_once('#')? {
        (KILN_TYPES_INTERFACE, "input-file") => Some(CompilerItem::KilnInputFile),
        _ => None,
    }
}

pub struct WadoCodeGenerator {
    output: String,
    indent: usize,
}

impl WadoCodeGenerator {
    #[must_use]
    pub fn new() -> Self {
        Self {
            output: String::new(),
            indent: 0,
        }
    }

    pub fn generate(&mut self, module: &WadoModule) -> String {
        self.output.clear();

        self.write_header(module);

        for type_def in &module.types {
            self.write_type_def(type_def);
            self.writeln("");
        }

        for resource in &module.resources {
            self.write_resource(resource);
            self.writeln("");
        }
        for effect in &module.interfaces {
            self.write_interface(effect);
            self.writeln("");
        }

        for world in &module.worlds {
            self.write_world(world);
            self.writeln("");
        }

        // normalize trailing newlines
        let mut s = self.output.trim_end().to_owned();
        s.push('\n');
        s
    }

    fn write_header(&mut self, module: &WadoModule) {
        // Emit `#![generated(...)]` with key-value metadata so that
        // `sources` / `by` survive formatting and can be consumed by tooling.
        // `#![generated]` itself marks the module as machine-generated.
        let mut parts = vec![String::from("by = \"wado-from-idl\"")];
        if !module.source_files.is_empty() {
            let quoted: Vec<String> = module
                .source_files
                .iter()
                .map(|s| format!("\"{s}\""))
                .collect();
            parts.push(format!("sources = [{}]", quoted.join(", ")));
        }
        self.writeln(&format!("#![generated({})]", parts.join(", ")));
        if let Some(identity) = &module.stdlib_identity {
            self.writeln(&format!("#![stdlib(\"{identity}\")]"));
        }
        if let Some(host) = module.wado_host_bound {
            self.writeln(&format!("#![wado_host_bound({})]", host.word()));
        }
        self.writeln("");

        // Cross-interface use imports
        for import in &module.imports {
            let names = import.type_names.join(", ");
            self.writeln(&format!("use {{ {names} }} from \"{}\";", import.from_path));
        }
        let lends_lists = module
            .interfaces
            .iter()
            .flat_map(|interface| &interface.functions)
            .chain(
                module
                    .resources
                    .iter()
                    .flat_map(|resource| &resource.methods),
            )
            .any(|f| f.params.iter().any(|p| p.lends_view));
        if lends_lists {
            self.writeln("use { ListView } from \"core:linear\";");
        }
    }

    fn write_type_def(&mut self, type_def: &WadoTypeDef) {
        match type_def {
            WadoTypeDef::Enum(e) => self.write_enum(e),
            WadoTypeDef::Flags(f) => self.write_flags(f),
            WadoTypeDef::Struct(s) => self.write_struct(s),
            WadoTypeDef::Variant(v) => self.write_variant(v),
            WadoTypeDef::Newtype(a) => {
                // Skip self-referential newtypes (e.g., `type Duration = Duration;`)
                // These occur when WIT re-exports a type from another interface via `use`.
                if let WadoType::Named(target_name) = &a.target
                    && target_name == &a.name
                {
                    return;
                }
                if let Some(ref attr) = a.cm_attr {
                    self.writeln(&format!("#[cm(\"{attr}\")]"));
                }
                self.writeln(&format!(
                    "pub type {} = {};",
                    a.name,
                    Self::format_type(&a.target)
                ));
                self.write_constants(&a.name, &a.constants);
            }
        }
    }

    fn write_enum(&mut self, e: &WadoEnum) {
        self.write_doc_comment(e.doc_comment.as_ref());
        if let Some(ref attr) = e.cm_attr {
            self.writeln(&format!("#[cm(\"{attr}\")]"));
        }
        self.writeln(&format!("pub enum {} {{", e.name));
        self.indent += 1;

        for variant in &e.variants {
            self.write_doc_comment(variant.doc_comment.as_ref());
            if let Some(ref attr) = variant.cm_attr {
                self.writeln(&format!("#[cm(\"{attr}\")]"));
            }
            self.writeln(&format!("{},", variant.name));
        }

        self.indent -= 1;
        self.writeln("}");
    }

    fn write_flags(&mut self, f: &WadoFlags) {
        self.write_doc_comment(f.doc_comment.as_ref());
        if let Some(ref attr) = f.cm_attr {
            self.writeln(&format!("#[cm(\"{attr}\")]"));
        }
        self.writeln(&format!("pub flags {} {{", f.name));
        self.indent += 1;

        for flag in &f.flags {
            self.write_doc_comment(flag.doc_comment.as_ref());
            self.writeln(&format!("#[cm(\"{}\")]", flag.cm_attr));
            self.writeln(&format!("{},", flag.name));
        }

        self.indent -= 1;
        self.writeln("}");
    }

    fn write_struct(&mut self, s: &WadoStruct) {
        self.write_doc_comment(s.doc_comment.as_ref());
        if let Some(ref attr) = s.cm_attr {
            self.writeln(&format!("#[cm(\"{attr}\")]"));
            if let Some(item) = compiler_item_of(attr) {
                self.writeln(&format!("#[{COMPILER_ITEM}(\"{}\")]", item.attr_name()));
            }
        }
        let affine = if s.is_affine { "affine " } else { "" };
        self.writeln(&format!("pub {affine}struct {} {{", s.name));
        self.indent += 1;

        for field in &s.fields {
            self.write_doc_comment(field.doc_comment.as_ref());
            self.writeln(&format!("#[cm(\"{}\")]", field.cm_attr));
            let default = field
                .default
                .as_ref()
                .map_or_else(String::new, |default| format!(" = {default}"));
            self.writeln(&format!(
                "pub {}: {}{default},",
                field.name,
                Self::format_type(&field.ty)
            ));
        }

        self.indent -= 1;
        self.writeln("}");
    }

    fn write_variant(&mut self, v: &WadoVariant) {
        self.write_doc_comment(v.doc_comment.as_ref());
        if let Some(ref attr) = v.cm_attr {
            self.writeln(&format!("#[cm(\"{attr}\")]"));
        }
        let affine = if v.is_affine { "affine " } else { "" };
        self.writeln(&format!("pub {affine}variant {} {{", v.name));
        self.indent += 1;

        for case in &v.cases {
            self.write_doc_comment(case.doc_comment.as_ref());
            if let Some(ref attr) = case.cm_attr {
                self.writeln(&format!("#[cm(\"{attr}\")]"));
            }
            match &case.payload {
                Some(ty) => self.writeln(&format!("{}({}),", case.name, Self::format_type(ty))),
                None => self.writeln(&format!("{},", case.name)),
            }
        }

        self.indent -= 1;
        self.writeln("}");
    }

    fn write_resource(&mut self, resource: &WadoResource) {
        self.write_doc_comment(resource.doc_comment.as_ref());
        let linearity = if resource.unrestricted {
            ", linearity = \"unrestricted\", repr = \"externref\""
        } else {
            ""
        };
        let classes = resource
            .classes
            .map(|classes| format!(", classes = \"{classes}\""))
            .unwrap_or_default();
        self.writeln(&format!(
            "#[cm(\"{}\"{linearity}{classes})]",
            resource.cm_attr
        ));
        let extends = resource
            .extends
            .as_ref()
            .map(|parent| format!(" extends {parent}"))
            .unwrap_or_default();

        // An affine resource drops through its own operation, so a handler
        // installed for it sees each drop (WEP: Affine Types).
        let drops = !resource.unrestricted;
        if resource.methods.is_empty() && resource.unavailable.is_empty() && !drops {
            self.writeln(&format!("pub resource {}{extends};", resource.name));
        } else {
            self.writeln(&format!("pub resource {}{extends} {{", resource.name));
            self.indent += 1;

            for method in &resource.methods {
                self.write_function(method);
            }
            for absent in &resource.unavailable {
                let receiver = if absent.instance { "&self" } else { "" };
                self.writeln(&format!("#[unavailable(\"{}\")]", absent.reason));
                self.writeln(&format!("fn {}({receiver});", absent.name));
            }
            if drops {
                self.writeln("/// Drop the resource. Scope exit drops one that nothing moved.");
                self.writeln("#[cm(\"resource-drop\")]");
                self.writeln("fn drop(self);");
            }

            self.indent -= 1;
            self.writeln("}");
        }

        self.write_constants(&resource.name, &resource.constants);
    }

    /// The `impl` block giving `owner` its `constants`, after a blank line.
    fn write_constants(&mut self, owner: &str, constants: &[WadoConstant]) {
        if constants.is_empty() {
            return;
        }
        self.writeln("");
        self.writeln(&format!("impl {owner} {{"));
        self.indent += 1;
        for constant in constants {
            self.writeln(&format!(
                "pub const {}: {} = {};",
                constant.name,
                Self::format_type(&constant.ty),
                constant.value
            ));
        }
        self.indent -= 1;
        self.writeln("}");
    }

    fn write_interface(&mut self, effect: &WadoInterface) {
        self.write_doc_comment(effect.doc_comment.as_ref());
        self.writeln(&format!("#[cm(\"{}\")]", effect.cm_interface));
        self.writeln(&format!("pub interface {} {{", effect.name));
        self.indent += 1;

        for func in &effect.functions {
            self.write_function(func);
        }

        self.indent -= 1;
        self.writeln("}");
    }

    fn write_function(&mut self, func: &WadoFunction) {
        self.write_doc_comment(func.doc_comment.as_ref());
        self.writeln(&format!("#[cm(\"{}\")]", func.cm_attr));

        // Emit #[cm_params] with original WIT kebab-case parameter names
        if !func.params.is_empty() {
            let wit_names: Vec<String> = func
                .params
                .iter()
                .map(|p| format!("\"{}\"", p.wit_name))
                .collect();
            self.writeln(&format!("#[cm_params({})]", wit_names.join(", ")));
        }

        let params = Self::format_params(&func.params);

        // For CM `async func` imports, the Wado-level signature returns
        // `AsyncCall<T>` instead of `T` (or `AsyncCall<()>` for WIT-void async
        // imports). Users then call `.wait()` on the task to block on
        // the result, or compose multiple tasks with `Selector`. The
        // CM canonical ABI is unchanged — the wrapping lives purely at
        // the Wado-level adapter synthesised by `cm_binding.rs`.
        //
        // The `async` keyword is retained in the effect declaration as
        // the signal to the binding synthesiser that this import should
        // be lowered with `canon lower async`. The synthesiser strips the
        // `AsyncCall<T>` wrapper to recover `T` when computing the CM ABI
        // layout for the outptr buffer.
        let return_type = if func.is_async {
            let inner = match (&func.return_type, func.never_returns) {
                (_, true) => "!".to_string(),
                (Some(ty), false) => Self::format_type(ty),
                (None, false) => "()".to_string(),
            };
            format!(" -> AsyncCall<{inner}>")
        } else {
            match (&func.return_type, func.never_returns) {
                (_, true) => " -> !".to_string(),
                (Some(ty), false) => format!(" -> {}", Self::format_type(ty)),
                (None, false) => String::new(),
            }
        };

        let async_kw = if func.is_async { "async " } else { "" };
        self.writeln(&format!(
            "{}fn {}({}){};",
            async_kw, func.name, params, return_type
        ));
    }

    fn write_world(&mut self, world: &WadoWorld) {
        self.write_doc_comment(world.doc_comment.as_ref());
        // Write the canonical WIT world name as an attribute
        self.writeln(&format!("#[cm(\"{}\")]", world.canonical_name));
        self.writeln(&format!("pub world {} {{", world.name));
        self.indent += 1;

        for import in &world.imports {
            self.write_world_import(import);
        }

        if !world.imports.is_empty() && !world.exports.is_empty() {
            self.writeln("");
        }

        for export in &world.exports {
            self.write_world_export(export);
        }

        self.indent -= 1;
        self.writeln("}");
    }

    fn write_world_import(&mut self, import: &WadoWorldImport) {
        self.writeln(&format!("import {};", import.interface_name));
    }

    fn write_world_export(&mut self, export: &WadoWorldExport) {
        match export {
            WadoWorldExport::Interface(iface) => self.write_world_export_interface(iface),
            WadoWorldExport::Function(func) => self.write_world_export_fn(func),
        }
    }

    fn write_world_export_interface(&mut self, iface: &WadoWorldExportInterface) {
        self.writeln(&format!("export {};", iface.interface_name));
    }

    fn write_world_export_fn(&mut self, func: &WadoWorldExportFn) {
        // World function exports keep `async` because it is part of the ABI.
        let async_kw = if func.is_async { "async " } else { "" };
        let params = Self::format_params(&func.params);
        let return_type = func
            .return_type
            .as_ref()
            .map(|ty| format!(" -> {}", Self::format_type(ty)))
            .unwrap_or_default();
        self.writeln(&format!(
            "export {}fn {}({}){};",
            async_kw, func.name, params, return_type
        ));
    }

    fn format_params(params: &[WadoParam]) -> String {
        params
            .iter()
            .map(|p| {
                if p.wit_name == "self" {
                    match &p.ty {
                        WadoType::Borrow(_) => "&self".to_string(),
                        _ => "self".to_string(),
                    }
                } else {
                    let default = p
                        .default
                        .as_ref()
                        .map(|value| format!(" = {value}"))
                        .unwrap_or_default();
                    let ty = match &p.ty {
                        WadoType::List(elem) if p.lends_view => {
                            format!("&ListView<{}>", Self::format_type(elem))
                        }
                        ty => Self::format_param_type(ty),
                    };
                    format!("{}: {ty}{default}", p.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The type of a parameter, the one place a `borrow` is a `&`.
    fn format_param_type(ty: &WadoType) -> String {
        match ty {
            WadoType::Borrow(inner) => format!("&{}", Self::format_type(inner)),
            ty => Self::format_type(ty),
        }
    }

    pub(crate) fn format_type(ty: &WadoType) -> String {
        match ty {
            WadoType::Bool
            | WadoType::Char
            | WadoType::I8
            | WadoType::I16
            | WadoType::I32
            | WadoType::I64
            | WadoType::I128
            | WadoType::U8
            | WadoType::U16
            | WadoType::U32
            | WadoType::U64
            | WadoType::U128
            | WadoType::F32
            | WadoType::F64 => ty.primitive_name().unwrap().to_string(),
            WadoType::String => "String".to_string(),
            WadoType::Option(inner) => format!("Option<{}>", Self::format_type(inner)),
            WadoType::Result { ok, err } => {
                let ok_ty = ok
                    .as_ref()
                    .map_or_else(|| "()".to_string(), |t| Self::format_type(t));
                let err_ty = err
                    .as_ref()
                    .map_or_else(|| "()".to_string(), |t| Self::format_type(t));
                format!("Result<{ok_ty}, {err_ty}>")
            }
            // A `list<u8>` is bytes, which Wado spells `ByteList` so serde and
            // `AsByteSlice` treat it as bytes rather than a list of numbers.
            WadoType::List(inner) if matches!(**inner, WadoType::U8) => "ByteList".to_string(),
            WadoType::List(inner) => format!("List<{}>", Self::format_type(inner)),
            WadoType::HashMap(key, value) => format!(
                "HashMap<{}, {}>",
                Self::format_type(key),
                Self::format_type(value)
            ),
            WadoType::Tuple(types) => {
                if types.is_empty() {
                    "()".to_string()
                } else {
                    let inner = types
                        .iter()
                        .map(Self::format_type)
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("[{inner}]")
                }
            }
            WadoType::Stream(inner) => format!("Stream<{}>", Self::format_type(inner)),
            WadoType::Future(inner) => format!("Future<{}>", Self::format_type(inner)),
            WadoType::Named(name) | WadoType::StringEnum(name) => name.clone(),
            WadoType::Dictionary(dictionary) => dictionary.name.clone(),
            WadoType::Union(union) => union.name.clone(),
            WadoType::Borrow(inner) => format!("Borrow<{}>", Self::format_type(inner)),
            WadoType::Callback {
                name: Some(name), ..
            } => name.clone(),
            WadoType::Callback {
                name: None,
                params,
                result,
                effect,
            } => {
                let params = params
                    .iter()
                    .map(Self::format_param_type)
                    .collect::<Vec<_>>()
                    .join(", ");
                let result = result
                    .as_ref()
                    .map_or_else(String::new, |r| format!(" -> {}", Self::format_type(r)));
                let effect = effect
                    .as_ref()
                    .map_or_else(String::new, |e| format!(" with {e}"));
                format!("fn({params}){result}{effect}")
            }
        }
    }

    fn write_doc_comment(&mut self, doc: Option<&String>) {
        if let Some(doc) = doc {
            for line in doc.lines() {
                self.writeln(&format!("/// {line}"));
            }
        }
    }

    fn writeln(&mut self, line: &str) {
        if line.is_empty() {
            self.output.push('\n');
        } else {
            let indent = "    ".repeat(self.indent);
            writeln!(self.output, "{indent}{line}").unwrap();
        }
    }
}

impl Default for WadoCodeGenerator {
    fn default() -> Self {
        Self::new()
    }
}
