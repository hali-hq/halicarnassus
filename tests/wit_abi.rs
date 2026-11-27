//! Verifies that `plugins/sdk/wit/halicarnassus.wit` remains ABI-compatible
//! with the frozen `hal:plugin@0.1.0` baseline in `tests/fixtures/hal-plugin-0.1.0.wit`.
//!
//! In the WebAssembly Component Model, Wasmtime checks imported/exported types
//! structurally by exact field/case list at instantiation time. Once public
//! plugins exist for `hal:plugin@0.1.0`:
//!
//! - **Allowed:** adding new types (`record`, `variant`, `enum`, `flags`, `type`)
//!   and adding new functions to imported interfaces (`host`).
//! - **Forbidden:** modifying or removing any existing type's fields/cases,
//!   modifying or removing any existing `host` function, or adding/modifying/removing
//!   any export on `world plugin`.
//!
//! To evolve an existing record or signature, add a new type and host function
//! alongside the old one (or introduce a new package version).

use std::collections::BTreeMap;
use std::path::Path;

use wit_parser::{
    Function, Handle, InterfaceId, PackageId, Resolve, Type, TypeDef, TypeDefKind, TypeOwner,
    WorldId, WorldItem,
};

const BASELINE_WIT: &str = include_str!("fixtures/hal-plugin-0.1.0.wit");
const CURRENT_WIT: &str = include_str!("../plugins/sdk/wit/halicarnassus.wit");

fn parse_wit(name: &str, src: &str) -> (Resolve, PackageId) {
    let mut resolve = Resolve::default();
    let pkg = resolve
        .push_str(Path::new(name), src)
        .unwrap_or_else(|e| panic!("failed to parse {name}: {e:#}"));
    (resolve, pkg)
}

fn format_type(resolve: &Resolve, ty: &Type) -> String {
    match ty {
        Type::Bool => "bool".into(),
        Type::U8 => "u8".into(),
        Type::U16 => "u16".into(),
        Type::U32 => "u32".into(),
        Type::U64 => "u64".into(),
        Type::S8 => "s8".into(),
        Type::S16 => "s16".into(),
        Type::S32 => "s32".into(),
        Type::S64 => "s64".into(),
        Type::F32 => "f32".into(),
        Type::F64 => "f64".into(),
        Type::Char => "char".into(),
        Type::String => "string".into(),
        Type::ErrorContext => "error-context".into(),
        Type::Id(id) => {
            let td = &resolve.types[*id];
            if let Some(name) = &td.name {
                // Follow `use` aliases so references resolve to their defining interface.
                if let TypeDefKind::Type(Type::Id(target)) = td.kind {
                    let target_td = &resolve.types[target];
                    if target_td.name.is_some() && target_td.owner != td.owner {
                        return format_type(resolve, &Type::Id(target));
                    }
                }
                match td.owner {
                    TypeOwner::Interface(iface_id) => {
                        let iface = &resolve.interfaces[iface_id];
                        let iface_name = iface.name.as_deref().unwrap_or("<anon>");
                        format!("{iface_name}.{name}")
                    }
                    TypeOwner::World(world_id) => {
                        let world = &resolve.worlds[world_id];
                        format!("world:{}.{name}", world.name)
                    }
                    TypeOwner::None => name.clone(),
                }
            } else {
                format_typedef_kind(resolve, td)
            }
        }
    }
}

fn format_typedef_kind(resolve: &Resolve, td: &TypeDef) -> String {
    match &td.kind {
        TypeDefKind::Record(r) => {
            let fields = r
                .fields
                .iter()
                .map(|f| format!("{}: {}", f.name, format_type(resolve, &f.ty)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("record {{ {fields} }}")
        }
        TypeDefKind::Variant(v) => {
            let cases = v
                .cases
                .iter()
                .map(|c| match &c.ty {
                    Some(ty) => format!("{}({})", c.name, format_type(resolve, ty)),
                    None => c.name.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("variant {{ {cases} }}")
        }
        TypeDefKind::Enum(e) => {
            let cases = e.cases.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ");
            format!("enum {{ {cases} }}")
        }
        TypeDefKind::Flags(f) => {
            let flags = f.flags.iter().map(|fl| fl.name.as_str()).collect::<Vec<_>>().join(", ");
            format!("flags {{ {flags} }}")
        }
        TypeDefKind::Tuple(t) => {
            let items = t.types.iter().map(|ty| format_type(resolve, ty)).collect::<Vec<_>>();
            format!("tuple<{}>", items.join(", "))
        }
        TypeDefKind::Option(inner) => format!("option<{}>", format_type(resolve, inner)),
        TypeDefKind::Result(r) => {
            let ok = r.ok.as_ref().map_or_else(|| "_".into(), |t| format_type(resolve, t));
            let err = r.err.as_ref().map_or_else(|| "_".into(), |t| format_type(resolve, t));
            format!("result<{ok}, {err}>")
        }
        TypeDefKind::List(inner) => format!("list<{}>", format_type(resolve, inner)),
        TypeDefKind::FixedLengthList(inner, len) => {
            format!("list<{}, {len}>", format_type(resolve, inner))
        }
        TypeDefKind::Type(inner) => format!("type {}", format_type(resolve, inner)),
        TypeDefKind::Resource => "resource".into(),
        TypeDefKind::Handle(Handle::Own(id)) => {
            format!("own<{}>", format_type(resolve, &Type::Id(*id)))
        }
        TypeDefKind::Handle(Handle::Borrow(id)) => {
            format!("borrow<{}>", format_type(resolve, &Type::Id(*id)))
        }
        TypeDefKind::Future(inner) => {
            let inner = inner.as_ref().map_or_else(|| "_".into(), |t| format_type(resolve, t));
            format!("future<{inner}>")
        }
        TypeDefKind::Stream(inner) => {
            let inner = inner.as_ref().map_or_else(|| "_".into(), |t| format_type(resolve, t));
            format!("stream<{inner}>")
        }
        TypeDefKind::Map(k, v) => {
            format!("map<{}, {}>", format_type(resolve, k), format_type(resolve, v))
        }
        TypeDefKind::Unknown => "unknown".into(),
    }
}

fn format_func(resolve: &Resolve, func: &Function) -> String {
    let params = func
        .params
        .iter()
        .map(|p| format!("{}: {}", p.name, format_type(resolve, &p.ty)))
        .collect::<Vec<_>>()
        .join(", ");
    match &func.result {
        Some(res) => format!("func({params}) -> {}", format_type(resolve, res)),
        None => format!("func({params})"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Import,
    Export,
}

impl Direction {
    fn label(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Export => "export",
        }
    }
}

struct AbiCheck<'a> {
    base: &'a Resolve,
    curr: &'a Resolve,
    errors: Vec<String>,
}

impl<'a> AbiCheck<'a> {
    fn check_interface(
        &mut self,
        iface_name: &str,
        base_iface: InterfaceId,
        curr_iface: InterfaceId,
    ) {
        let base = &self.base.interfaces[base_iface];
        let curr = &self.curr.interfaces[curr_iface];

        for (type_name, base_tid) in &base.types {
            let Some(curr_tid) = curr.types.get(type_name) else {
                self.errors.push(format!("interface `{iface_name}`: removed type `{type_name}`"));
                continue;
            };
            let base_sig = format_typedef_kind(self.base, &self.base.types[*base_tid]);
            let curr_sig = format_typedef_kind(self.curr, &self.curr.types[*curr_tid]);
            if base_sig != curr_sig {
                self.errors.push(format!(
                    "interface `{iface_name}`: type `{type_name}` changed\n  baseline: {base_sig}\n  current:  {curr_sig}"
                ));
            }
        }

        for (func_name, base_fn) in &base.functions {
            let Some(curr_fn) = curr.functions.get(func_name) else {
                self.errors
                    .push(format!("interface `{iface_name}`: removed function `{func_name}`"));
                continue;
            };
            let base_sig = format_func(self.base, base_fn);
            let curr_sig = format_func(self.curr, curr_fn);
            if base_sig != curr_sig {
                self.errors.push(format!(
                    "interface `{iface_name}`: function `{func_name}` changed\n  baseline: {base_sig}\n  current:  {curr_sig}"
                ));
            }
        }
    }

    fn check_world_items(
        &mut self,
        world_name: &str,
        dir: Direction,
        base_items: &BTreeMap<String, &WorldItem>,
        curr_items: &BTreeMap<String, &WorldItem>,
    ) {
        let label = dir.label();
        for (name, base_item) in base_items {
            let Some(curr_item) = curr_items.get(name) else {
                self.errors.push(format!("world `{world_name}`: removed {label} `{name}`"));
                continue;
            };
            match (base_item, curr_item) {
                (WorldItem::Function(bf), WorldItem::Function(cf)) => {
                    let bs = format_func(self.base, bf);
                    let cs = format_func(self.curr, cf);
                    if bs != cs {
                        self.errors.push(format!(
                            "world `{world_name}`: {label} `{name}` changed\n  baseline: {bs}\n  current:  {cs}"
                        ));
                    }
                }
                (WorldItem::Type { id: bt, .. }, WorldItem::Type { id: ct, .. }) => {
                    let bs = format_typedef_kind(self.base, &self.base.types[*bt]);
                    let cs = format_typedef_kind(self.curr, &self.curr.types[*ct]);
                    if bs != cs {
                        self.errors.push(format!(
                            "world `{world_name}`: {label} type `{name}` changed\n  baseline: {bs}\n  current:  {cs}"
                        ));
                    }
                }
                (WorldItem::Interface { id: bi, .. }, WorldItem::Interface { id: ci, .. }) => {
                    if dir == Direction::Export {
                        let base_iface = &self.base.interfaces[*bi];
                        let curr_iface = &self.curr.interfaces[*ci];
                        for func_name in curr_iface.functions.keys() {
                            if !base_iface.functions.contains_key(func_name) {
                                self.errors.push(format!(
                                    "world `{world_name}`: exported interface `{name}` added required function `{func_name}` (breaks prebuilt plugins)"
                                ));
                            }
                        }
                    }
                }
                _ => {
                    self.errors
                        .push(format!("world `{world_name}`: {label} `{name}` changed kind"));
                }
            }
        }

        if dir == Direction::Export {
            for name in curr_items.keys() {
                if !base_items.contains_key(name) {
                    self.errors.push(format!(
                        "world `{world_name}`: added required export `{name}` (breaks prebuilt plugins)"
                    ));
                }
            }
        }
    }

    fn check_world(&mut self, world_name: &str, base_world_id: WorldId, curr_world_id: WorldId) {
        let base_world = &self.base.worlds[base_world_id];
        let curr_world = &self.curr.worlds[curr_world_id];

        let base_imports: BTreeMap<String, &WorldItem> =
            base_world.imports.iter().map(|(k, v)| (self.base.name_world_key(k), v)).collect();
        let curr_imports: BTreeMap<String, &WorldItem> =
            curr_world.imports.iter().map(|(k, v)| (self.curr.name_world_key(k), v)).collect();
        self.check_world_items(world_name, Direction::Import, &base_imports, &curr_imports);

        let base_exports: BTreeMap<String, &WorldItem> =
            base_world.exports.iter().map(|(k, v)| (self.base.name_world_key(k), v)).collect();
        let curr_exports: BTreeMap<String, &WorldItem> =
            curr_world.exports.iter().map(|(k, v)| (self.curr.name_world_key(k), v)).collect();
        self.check_world_items(world_name, Direction::Export, &base_exports, &curr_exports);
    }
}

fn check_abi_compat(baseline_src: &str, current_src: &str) -> Vec<String> {
    let (base_resolve, base_pkg_id) = parse_wit("baseline.wit", baseline_src);
    let (curr_resolve, curr_pkg_id) = parse_wit("current.wit", current_src);

    let base_pkg = &base_resolve.packages[base_pkg_id];
    let curr_pkg = &curr_resolve.packages[curr_pkg_id];
    let mut check = AbiCheck { base: &base_resolve, curr: &curr_resolve, errors: Vec::new() };

    if base_pkg.name != curr_pkg.name {
        check.errors.push(format!(
            "package name/version changed from `{}` to `{}`",
            base_pkg.name, curr_pkg.name
        ));
    }

    // Every baseline interface must exist and keep all existing types & functions intact.
    for (iface_name, base_iface_id) in &base_pkg.interfaces {
        let Some(curr_iface_id) = curr_pkg.interfaces.get(iface_name) else {
            check.errors.push(format!("removed interface `{iface_name}`"));
            continue;
        };
        check.check_interface(iface_name, *base_iface_id, *curr_iface_id);
    }

    // Every baseline world must keep all existing imports and have the exact same exports
    // (adding a new required export breaks prebuilt components at instantiation time).
    for (world_name, base_world_id) in &base_pkg.worlds {
        let Some(curr_world_id) = curr_pkg.worlds.get(world_name) else {
            check.errors.push(format!("removed world `{world_name}`"));
            continue;
        };
        check.check_world(world_name, *base_world_id, *curr_world_id);
    }

    check.errors
}

#[test]
fn wit_0_1_0_is_abi_compatible_with_baseline() {
    let errors = check_abi_compat(BASELINE_WIT, CURRENT_WIT);
    assert!(
        errors.is_empty(),
        "plugins/sdk/wit/halicarnassus.wit broke hal:plugin@0.1.0 ABI compatibility:\n\n{}\n\n\
         Keep existing records, variants, enums, host functions, and world exports immutable in \
         0.1.0. Add new types and host functions alongside the existing ones instead.",
        errors.join("\n\n")
    );
}

#[test]
fn additive_changes_are_allowed() {
    let base = r#"
        package test:plugin@0.1.0;
        interface types {
            record project { path: string, name: string }
        }
        interface host {
            use types.{project};
            projects: func() -> list<project>;
        }
        world plugin {
            import host;
            export run: func();
        }
    "#;
    let next = r#"
        package test:plugin@0.1.0;
        interface types {
            record project-icon { path: string, icon: option<string> }
            record project { path: string, name: string }
        }
        interface host {
            use types.{project, project-icon};
            projects: func() -> list<project>;
            project-icons: func() -> list<project-icon>;
        }
        world plugin {
            import host;
            export run: func();
        }
    "#;
    assert_eq!(check_abi_compat(base, next), Vec::<String>::new());
}

#[test]
fn mutating_existing_record_or_export_is_rejected() {
    let base = r#"
        package test:plugin@0.1.0;
        interface types {
            record project { path: string, name: string }
            enum mode { a, b }
        }
        interface host {
            use types.{project, mode};
            projects: func() -> list<project>;
            get-mode: func() -> mode;
        }
        world plugin {
            import host;
            export run: func();
        }
    "#;
    let broken = r#"
        package test:plugin@0.1.0;
        interface types {
            record project { path: string, name: string, icon: option<string> }
            enum mode { a, b, c }
        }
        interface host {
            use types.{project, mode};
            projects: func() -> list<project>;
        }
        world plugin {
            import host;
            export run: func();
            export extra: func();
        }
    "#;
    let errors = check_abi_compat(base, broken);
    assert!(errors.iter().any(|e| e.contains("type `project` changed")), "{errors:?}");
    assert!(errors.iter().any(|e| e.contains("type `mode` changed")), "{errors:?}");
    assert!(errors.iter().any(|e| e.contains("removed function `get-mode`")), "{errors:?}");
    assert!(errors.iter().any(|e| e.contains("added required export `extra`")), "{errors:?}");
}
