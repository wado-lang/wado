//! What the functions and globals of a WIR package refer to, and so what
//! running a function may reach.

use crate::hashmap::{IndexMap, IndexSet};
use crate::name::cm_import_interface;
use crate::wir::{WirExportDesc, WirImportDesc, WirInstr, WirPackage};

/// What a body or an initializer refers to.
#[derive(Default)]
pub struct WirRefs {
    /// By a call or a `ref.func`, as absolute indices.
    pub funcs: IndexSet<u32>,
    /// By name.
    pub globals: IndexSet<String>,
}

impl WirRefs {
    pub fn of<'a>(instrs: impl IntoIterator<Item = &'a WirInstr>) -> Self {
        let mut refs = Self::default();
        for instr in instrs {
            refs.add(instr);
        }
        refs
    }

    pub fn add(&mut self, instr: &WirInstr) {
        if let WirInstr::Call { func_id, .. } | WirInstr::RefFunc { func_id } = instr {
            self.funcs.insert(func_id.index());
        }
        if let WirInstr::GlobalGet { name, .. } | WirInstr::GlobalSet { name, .. } = instr {
            self.globals.insert(name.fq.clone());
        }
        instr.for_each_child(&mut |child| self.add(child));
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Node {
    Func(u32),
    Global(String),
}

/// The functions and globals referring to each one.
type Referrers = IndexMap<Node, Vec<Node>>;

fn referrers(module: &WirPackage) -> Referrers {
    let mut referrers = Referrers::default();
    let mut add = |from: Node, refs: WirRefs| {
        let globals = refs.globals.into_iter().map(Node::Global);
        for to in refs.funcs.into_iter().map(Node::Func).chain(globals) {
            referrers.entry(to).or_default().push(from.clone());
        }
    };
    for (position, func) in module.functions.iter().enumerate() {
        let node = Node::Func(module.defined_func_index(position));
        add(node, WirRefs::of(&func.body));
    }
    for global in &module.globals {
        // A closure in a constant global holds a function no body refers to.
        let node = Node::Global(global.name.fq.clone());
        add(node, WirRefs::of([&global.init]));
    }
    referrers
}

/// Each function export of `module`, and the component imports that running it
/// may call, by the names the component imports them under.
pub fn imports_reached_by_exports(module: &WirPackage) -> IndexMap<&str, Vec<&str>> {
    let referrers = referrers(module);
    let mut reached: IndexMap<&str, Vec<&str>> = IndexMap::default();
    for (interface, functions) in imported_functions(module) {
        let reaching = reaching(functions, &referrers);
        for export in &module.exports {
            let WirExportDesc::Func { func_id } = &export.desc else {
                continue;
            };
            let imports = reached.entry(&export.name).or_default();
            if reaching.contains(&Node::Func(func_id.index())) {
                imports.push(interface);
            }
        }
    }
    reached
}

/// The functions `module` imports from each component import.
fn imported_functions(module: &WirPackage) -> IndexMap<&str, Vec<Node>> {
    let mut imported: IndexMap<&str, Vec<Node>> = IndexMap::default();
    let functions = module
        .imports
        .iter()
        .filter(|import| matches!(import.desc, WirImportDesc::Func { .. }));
    for (index, import) in functions.enumerate() {
        if let Some(interface) = cm_import_interface(&import.module, &import.field) {
            let index = u32::try_from(index).expect("function count fits u32");
            imported
                .entry(interface)
                .or_default()
                .push(Node::Func(index));
        }
    }
    imported
}

/// `nodes` and all that refer to one, directly or through others.
fn reaching(nodes: Vec<Node>, referrers: &Referrers) -> IndexSet<Node> {
    let mut reaching = IndexSet::default();
    let mut pending = nodes;
    while let Some(node) = pending.pop() {
        if !reaching.contains(&node) {
            pending.extend(referrers.get(&node).into_iter().flatten().cloned());
            reaching.insert(node);
        }
    }
    reaching
}
