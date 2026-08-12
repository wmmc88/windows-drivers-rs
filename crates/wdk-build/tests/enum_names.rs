// Copyright (c) Microsoft Corporation
// License: MIT OR Apache-2.0

//! Tests for [`wdk_build::enum_names`] covering the bindgen output shapes that
//! WDK headers produce, including the cases where the C `typedef` name is not
//! the tag with its leading underscore removed.

use wdk_build::enum_names::EnumModuleNames;

/// Bindgen's constified-enum output for `typedef enum _TAG { .. } NAME;`.
fn enum_module(tag: &str, typedef: &str, variant: &str) -> String {
    format!(
        "pub mod {tag} {{
    pub type Type = ::core::ffi::c_int;
    pub const {variant}: Type = 1;
}}
pub use self::{tag}::Type as {typedef};
"
    )
}

#[test]
fn renames_tag_to_typedef() {
    let source = enum_module("_WDF_TRI_STATE", "WDF_TRI_STATE", "WdfFalse");
    let names = EnumModuleNames::from_source(&source).unwrap();

    assert_eq!(names.typedef_for("_WDF_TRI_STATE"), Some("WDF_TRI_STATE"));
}

/// The typedef name is authoritative even when it shares no stem with the tag.
/// Every case here is taken from real WDK headers, where stripping the leading
/// underscore would invent a name that appears nowhere in the C API.
#[test]
fn uses_typedef_name_not_stripped_tag() {
    for (tag, typedef) in [
        ("_FSINFOCLASS", "FS_INFORMATION_CLASS"),
        ("_MM_SYSTEM_SIZE", "MM_SYSTEMSIZE"),
        ("_CM_ERROR_CONTROL_TYPE", "SERVICE_ERROR_TYPE"),
        ("_CM_SERVICE_LOAD_TYPE", "SERVICE_LOAD_TYPE"),
        ("_CM_SERVICE_NODE_TYPE", "SERVICE_NODE_TYPE"),
    ] {
        let source = enum_module(tag, typedef, "SomeVariant");
        let names = EnumModuleNames::from_source(&source).unwrap();

        assert_eq!(names.typedef_for(tag), Some(typedef), "for tag {tag}");
    }
}

/// An enum with no `typedef` keeps its tag, since the tag is then the only name
/// C gives it.
#[test]
fn leaves_tag_without_typedef_alone() {
    let source = "pub mod _LCN_WEAK_REFERENCE_STATE {
    pub type Type = ::core::ffi::c_int;
    pub const LcnWeakReferenceInvalid: Type = 0;
}
";
    let names = EnumModuleNames::from_source(source).unwrap();

    assert_eq!(names.typedef_for("_LCN_WEAK_REFERENCE_STATE"), None);
    assert!(names.is_empty());
}

/// `typedef enum _TAG { .. } FIRST, SECOND;` is legal C. The first typedef in
/// declaration order wins and the second stays an alias.
#[test]
fn picks_first_typedef_in_declaration_order() {
    let source = "pub mod _RTL_UMS_SCHEDULER_REASON {
    pub type Type = ::core::ffi::c_int;
    pub const UmsSchedulerStartup: Type = 0;
}
pub use self::_RTL_UMS_SCHEDULER_REASON::Type as RTL_UMS_SCHEDULER_REASON;
pub use self::_RTL_UMS_SCHEDULER_REASON::Type as UMS_SCHEDULER_REASON;
";
    let names = EnumModuleNames::from_source(source).unwrap();

    assert_eq!(
        names.typedef_for("_RTL_UMS_SCHEDULER_REASON"),
        Some("RTL_UMS_SCHEDULER_REASON")
    );
}

/// C keeps tag names and `typedef` names in separate namespaces, so a `struct`
/// may already hold the name an enum would be renamed into. Renaming anyway
/// would emit two definitions of it.
#[test]
fn skips_rename_when_name_is_already_taken() {
    let source = "pub struct COLLIDING_NAME {
    pub x: ::core::ffi::c_int,
}
pub mod _SOME_ENUM_TAG {
    pub type Type = ::core::ffi::c_int;
    pub const SomeEnumOne: Type = 1;
}
pub use self::_SOME_ENUM_TAG::Type as COLLIDING_NAME;
";
    let names = EnumModuleNames::from_source(source).unwrap();

    assert_eq!(names.typedef_for("_SOME_ENUM_TAG"), None);
}

#[test]
fn rewrite_renames_module_and_drops_redundant_alias() {
    let source = enum_module("_WDF_TRI_STATE", "WDF_TRI_STATE", "WdfFalse");
    let names = EnumModuleNames::from_source(&source).unwrap();

    let rewritten = names.rewrite(&source).unwrap();

    assert!(rewritten.contains("pub mod WDF_TRI_STATE"));
    assert!(!rewritten.contains("_WDF_TRI_STATE"));
    assert!(!rewritten.contains("pub use"));
}

/// References to the tag inside the defining file follow the module's new name.
#[test]
fn rewrite_repoints_tag_qualified_references() {
    let source = format!(
        "{}pub type PWDF_TRI_STATE = *mut _WDF_TRI_STATE::Type;\n",
        enum_module("_WDF_TRI_STATE", "WDF_TRI_STATE", "WdfFalse")
    );
    let names = EnumModuleNames::from_source(&source).unwrap();

    let rewritten = names.rewrite(&source).unwrap();

    assert!(rewritten.contains("*mut WDF_TRI_STATE::Type"));
}

/// A file that reached the enum through `use crate::types::*` refers to it by
/// the bare typedef name. That name resolves to a module after the rename, so
/// it has to gain an explicit `::Type`.
#[test]
fn rewrite_qualifies_bare_typedef_references_in_type_position() {
    let names = EnumModuleNames::from_source(&enum_module(
        "_KINTERRUPT_MODE",
        "KINTERRUPT_MODE",
        "LevelSensitive",
    ))
    .unwrap();

    let consumer = "pub struct GpioConfig {
    pub InterruptMode: KINTERRUPT_MODE,
}
";
    let rewritten = names.rewrite(consumer).unwrap();

    assert!(
        rewritten.contains("InterruptMode: KINTERRUPT_MODE::Type"),
        "got: {rewritten}"
    );
}

/// The rewrite must not disturb a name that merely resembles a renamed enum.
#[test]
fn rewrite_leaves_unrelated_names_alone() {
    let names = EnumModuleNames::from_source(&enum_module(
        "_KINTERRUPT_MODE",
        "KINTERRUPT_MODE",
        "LevelSensitive",
    ))
    .unwrap();

    let consumer = "pub struct S {
    pub a: KINTERRUPT_MODE_EXTRA,
    pub b: PKINTERRUPT_MODE,
}
";
    let rewritten = names.rewrite(consumer).unwrap();

    assert!(rewritten.contains("a: KINTERRUPT_MODE_EXTRA,"), "got: {rewritten}");
    assert!(rewritten.contains("b: PKINTERRUPT_MODE,"), "got: {rewritten}");
}

/// A second `typedef` for the same enum chains off the first alias rather than
/// the module: bindgen emits `pub use self::FIRST as SECOND;`. Once the module
/// owns `FIRST`, that chain has to resolve through its `Type`.
#[test]
fn rewrite_repoints_chained_alias_through_type() {
    let source = "pub mod _CLS_LOG_INFORMATION_CLASS {
    pub type Type = ::core::ffi::c_int;
    pub const ClsLogBasic: Type = 0;
}
pub use self::_CLS_LOG_INFORMATION_CLASS::Type as CLS_LOG_INFORMATION_CLASS;
pub use self::CLS_LOG_INFORMATION_CLASS as CLFS_LOG_INFORMATION_CLASS;
pub type PCLFS_LOG_INFORMATION_CLASS = *mut CLFS_LOG_INFORMATION_CLASS;
";
    let names = EnumModuleNames::from_source(source).unwrap();
    let rewritten = names.rewrite(source).unwrap();

    assert!(
        rewritten.contains("pub use self::CLS_LOG_INFORMATION_CLASS::Type as CLFS_LOG_INFORMATION_CLASS;"),
        "got: {rewritten}"
    );
    // The chained name still denotes a type, so references to it are untouched.
    assert!(
        rewritten.contains("*mut CLFS_LOG_INFORMATION_CLASS;"),
        "got: {rewritten}"
    );
}

/// A tag with several typedefs keeps the extra aliases. Those still reach the
/// enum through the old tag, so they follow the module's new name.
#[test]
fn rewrite_repoints_surviving_extra_alias() {
    let source = "pub mod _MM_MDL_PAGE_CONTENTS_STATE {
    pub type Type = ::core::ffi::c_int;
    pub const MmMdlPageContentsDynamic: Type = 0;
}
pub use self::_MM_MDL_PAGE_CONTENTS_STATE::Type as MM_MDL_PAGE_CONTENTS_STATE;
pub use self::_MM_MDL_PAGE_CONTENTS_STATE::Type as PMM_MDL_PAGE_CONTENTS_STATE;
";
    let names = EnumModuleNames::from_source(source).unwrap();
    let rewritten = names.rewrite(source).unwrap();

    assert!(rewritten.contains("pub mod MM_MDL_PAGE_CONTENTS_STATE"));
    assert!(
        rewritten.contains(
            "pub use self::MM_MDL_PAGE_CONTENTS_STATE::Type as PMM_MDL_PAGE_CONTENTS_STATE;"
        ),
        "got: {rewritten}"
    );
    assert!(!rewritten.contains("_MM_MDL_PAGE_CONTENTS_STATE"), "got: {rewritten}");
}

/// A reference can carry a namespace prefix. Renaming only the first segment
/// would leave `crate::FOO` naming a module in type position.
#[test]
fn rewrite_handles_namespace_qualified_references() {
    let names = EnumModuleNames::from_source(&enum_module(
        "_WDF_TRI_STATE",
        "WDF_TRI_STATE",
        "WdfFalse",
    ))
    .unwrap();

    let consumer = "pub struct S {
    pub a: crate::WDF_TRI_STATE,
    pub b: *mut super::_WDF_TRI_STATE::Type,
}
";
    let rewritten = names.rewrite(consumer).unwrap();

    assert!(rewritten.contains("a: crate::WDF_TRI_STATE::Type"), "got: {rewritten}");
    assert!(rewritten.contains("b: *mut super::WDF_TRI_STATE::Type"), "got: {rewritten}");
}

/// An already-qualified reference must not gain a second `::Type`.
#[test]
fn rewrite_is_idempotent_on_qualified_references() {
    let source = enum_module("_WDF_TRI_STATE", "WDF_TRI_STATE", "WdfFalse");
    let names = EnumModuleNames::from_source(&source).unwrap();

    let once = names.rewrite(&source).unwrap();
    let twice = names.rewrite(&once).unwrap();

    assert_eq!(once, twice, "rewrite should be idempotent");
    assert!(!twice.contains("Type::Type"), "got: {twice}");
}

/// Grouped and bare imports still reach the enum through the old tag.
#[test]
fn rewrite_handles_grouped_and_bare_imports() {
    let names = EnumModuleNames::from_source(&enum_module(
        "_WDF_TRI_STATE",
        "WDF_TRI_STATE",
        "WdfFalse",
    ))
    .unwrap();

    let consumer = "pub use crate::{_WDF_TRI_STATE, Other};
pub use crate::_WDF_TRI_STATE;
";
    let rewritten = names.rewrite(consumer).unwrap();

    assert!(!rewritten.contains("_WDF_TRI_STATE"), "got: {rewritten}");
    assert!(rewritten.contains("Other"), "got: {rewritten}");
}

#[test]
fn merge_keeps_existing_entries() {
    let mut base =
        EnumModuleNames::from_source(&enum_module("_WDF_TRI_STATE", "WDF_TRI_STATE", "WdfFalse"))
            .unwrap();
    let subset = EnumModuleNames::from_source(&enum_module(
        "_HIDP_REPORT_TYPE",
        "HIDP_REPORT_TYPE",
        "HidP_Input",
    ))
    .unwrap();

    base.merge(&subset);

    assert_eq!(base.len(), 2);
    assert_eq!(base.typedef_for("_HIDP_REPORT_TYPE"), Some("HIDP_REPORT_TYPE"));
}
