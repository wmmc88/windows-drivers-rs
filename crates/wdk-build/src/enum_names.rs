// Copyright (c) Microsoft Corporation
// License: MIT OR Apache-2.0

//! Renames bindgen's constified enum modules from the C tag name to the C
//! `typedef` name.
//!
//! WDK headers declare enums as `typedef enum _TAG { .. } NAME;`. Bindgen names
//! the generated module after the tag and emits a separate alias for the
//! typedef:
//!
//! ```ignore
//! pub mod _WDF_TRI_STATE {
//!     pub type Type = ::core::ffi::c_int;
//!     pub const WdfFalse: Type = 0;
//! }
//! pub use self::_WDF_TRI_STATE::Type as WDF_TRI_STATE;
//! ```
//!
//! The alias names the inner `Type`, not the module, so the variants are only
//! reachable through the underscore-prefixed path. Renaming the module to the
//! typedef name makes `WDF_TRI_STATE::WdfFalse` resolve and lets the alias be
//! dropped.

use std::collections::HashMap;

use syn::{
    Item,
    ItemUse,
    TypePath,
    UseTree,
    visit_mut::{self, VisitMut},
};
use thiserror::Error;

/// Errors produced while collecting or applying enum module renames.
#[derive(Debug, Error)]
pub enum EnumNamesError {
    /// `syn` failed to parse the bindgen-emitted source as Rust.
    #[error("failed to parse bindgen output as Rust")]
    Parse(#[source] syn::Error),

    /// A rename target was not a legal Rust identifier.
    #[error("`{name}` is not a valid Rust identifier")]
    InvalidIdent {
        /// The rejected name.
        name: String,
        /// Underlying parse failure.
        #[source]
        source: syn::Error,
    },
}

/// Maps each constified enum module's C tag name to the C `typedef` name that
/// should replace it.
#[derive(Debug, Default, Clone)]
pub struct EnumModuleNames {
    tag_to_typedef: HashMap<String, String>,
}

impl EnumModuleNames {
    /// Collects renames from one bindgen-emitted source file.
    ///
    /// A module is renamed only when exactly one candidate typedef names it and
    /// nothing else already holds that name. Modules with no typedef keep their
    /// tag, because the tag is then the only name C gives the enum.
    ///
    /// # Errors
    ///
    /// Returns [`EnumNamesError::Parse`] if `source` is not valid Rust.
    pub fn from_source(source: &str) -> Result<Self, EnumNamesError> {
        let file = syn::parse_str::<syn::File>(source).map_err(EnumNamesError::Parse)?;

        let enum_modules: Vec<String> = file
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Mod(m) if is_constified_enum_module(m) => Some(m.ident.to_string()),
                _ => None,
            })
            .collect();

        // Candidate typedefs, in source order, for each tag.
        let mut candidates: HashMap<String, Vec<String>> = HashMap::new();
        for item in &file.items {
            if let Item::Use(item_use) = item
                && let Some((tag, typedef)) = constified_enum_alias(item_use)
            {
                candidates.entry(tag).or_default().push(typedef);
            }
        }

        // Every name the file already binds, so a rename cannot shadow one.
        let occupied: Vec<String> = file.items.iter().filter_map(top_level_type_name).collect();

        let mut tag_to_typedef = HashMap::new();
        for tag in &enum_modules {
            let Some(names) = candidates.get(tag) else {
                continue;
            };
            // Multiple typedefs for one tag are legal C; the first in
            // declaration order is the name a reader meets first, and the rest
            // stay as aliases.
            let typedef = &names[0];
            let claimed_elsewhere = occupied.iter().any(|name| name == typedef && name != tag)
                || candidates
                    .iter()
                    .any(|(other, list)| other != tag && list.first() == Some(typedef));
            if claimed_elsewhere {
                continue;
            }
            tag_to_typedef.insert(tag.clone(), typedef.clone());
        }

        Ok(Self { tag_to_typedef })
    }

    /// Folds `other`'s renames into this map, keeping existing entries.
    pub fn merge(&mut self, other: &Self) {
        for (tag, typedef) in &other.tag_to_typedef {
            self.tag_to_typedef
                .entry(tag.clone())
                .or_insert_with(|| typedef.clone());
        }
    }

    /// Returns the typedef name that replaces `tag`, if any.
    #[must_use]
    pub fn typedef_for(&self, tag: &str) -> Option<&str> {
        self.tag_to_typedef.get(tag).map(String::as_str)
    }

    /// Returns whether `name` is a typedef this map renames a module into.
    ///
    /// Such a name belonged to an alias that the rename makes redundant, so
    /// callers holding names collected before the rewrite can drop it.
    #[must_use]
    pub fn is_renamed_alias(&self, name: &str) -> bool {
        self.tag_to_typedef.values().any(|typedef| typedef == name)
    }

    /// Returns the number of enum modules that will be renamed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tag_to_typedef.len()
    }

    /// Returns whether any enum module will be renamed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tag_to_typedef.is_empty()
    }

    /// Applies the renames to `source` and returns the rewritten Rust.
    ///
    /// Renames each enum module this map covers, drops the alias the rename
    /// makes redundant, and repoints references. References arrive in two
    /// shapes: `_TAG::Type` inside the file that defines the enum, and a bare
    /// typedef name in files that reached the enum through
    /// `use crate::types::*`. The latter must gain an explicit `::Type`, since
    /// after the rename that name resolves to a module rather than a type.
    ///
    /// # Errors
    ///
    /// Returns [`EnumNamesError::Parse`] if `source` is not valid Rust, or
    /// [`EnumNamesError::InvalidIdent`] if a typedef name is not a legal
    /// identifier.
    pub fn rewrite(&self, source: &str) -> Result<String, EnumNamesError> {
        let mut file = syn::parse_str::<syn::File>(source).map_err(EnumNamesError::Parse)?;

        file.items.retain(|item| match item {
            Item::Use(item_use) => constified_enum_alias(item_use)
                .is_none_or(|(tag, typedef)| self.typedef_for(&tag) != Some(typedef.as_str())),
            _ => true,
        });

        let mut renamer = Renamer {
            names: self,
            error: None,
        };
        renamer.visit_file_mut(&mut file);
        if let Some(error) = renamer.error {
            return Err(error);
        }

        Ok(prettyplease::unparse(&file))
    }
}

/// Rewrites module declarations and type paths to the renamed enum names.
struct Renamer<'a> {
    names: &'a EnumModuleNames,
    error: Option<EnumNamesError>,
}

impl Renamer<'_> {
    fn ident(&mut self, name: &str) -> Option<syn::Ident> {
        match syn::parse_str::<syn::Ident>(name) {
            Ok(ident) => Some(ident),
            Err(source) => {
                if self.error.is_none() {
                    self.error = Some(EnumNamesError::InvalidIdent {
                        name: name.to_owned(),
                        source,
                    });
                }
                None
            }
        }
    }
}

impl VisitMut for Renamer<'_> {
    fn visit_use_tree_mut(&mut self, tree: &mut UseTree) {
        match tree {
            // An extra alias for a multi-typedef tag still reaches the enum
            // through the old tag, so it follows the module's new name.
            UseTree::Path(path) => {
                if let Some(typedef) = self
                    .names
                    .typedef_for(&path.ident.to_string())
                    .map(ToOwned::to_owned)
                    && let Some(ident) = self.ident(&typedef)
                {
                    path.ident = ident;
                }
            }
            UseTree::Name(name) => {
                if let Some(typedef) = self
                    .names
                    .typedef_for(&name.ident.to_string())
                    .map(ToOwned::to_owned)
                    && let Some(ident) = self.ident(&typedef)
                {
                    name.ident = ident;
                }
            }
            UseTree::Rename(rename) => {
                if let Some(typedef) = self
                    .names
                    .typedef_for(&rename.ident.to_string())
                    .map(ToOwned::to_owned)
                    && let Some(ident) = self.ident(&typedef)
                {
                    rename.ident = ident;
                } else if self.names.is_renamed_alias(&rename.ident.to_string())
                    && let Some(type_ident) = self.ident("Type")
                {
                    // A second typedef can chain off the first alias:
                    // `pub use self::ALIAS as OTHER;`. Once ALIAS names a
                    // module, the chain has to go through its `Type`.
                    *tree = UseTree::Path(syn::UsePath {
                        ident: rename.ident.clone(),
                        colon2_token: <syn::Token![::]>::default(),
                        tree: Box::new(UseTree::Rename(syn::UseRename {
                            ident: type_ident,
                            as_token: rename.as_token,
                            rename: rename.rename.clone(),
                        })),
                    });
                    return;
                }
            }
            UseTree::Glob(_) | UseTree::Group(_) => {}
        }
        visit_mut::visit_use_tree_mut(self, tree);
    }

    fn visit_item_mod_mut(&mut self, item_mod: &mut syn::ItemMod) {
        if is_constified_enum_module(item_mod)
            && let Some(typedef) = self
                .names
                .typedef_for(&item_mod.ident.to_string())
                .map(ToOwned::to_owned)
            && let Some(ident) = self.ident(&typedef)
        {
            item_mod.ident = ident;
        }
        visit_mut::visit_item_mod_mut(self, item_mod);
    }

    fn visit_type_path_mut(&mut self, type_path: &mut TypePath) {
        visit_mut::visit_type_path_mut(self, type_path);

        // A reference can carry a namespace prefix (`crate::FOO`), so rename
        // any segment naming a tag rather than only the first.
        for index in 0..type_path.path.segments.len() {
            let segment_name = type_path.path.segments[index].ident.to_string();
            if let Some(typedef) = self.names.typedef_for(&segment_name).map(ToOwned::to_owned)
                && let Some(ident) = self.ident(&typedef)
            {
                type_path.path.segments[index].ident = ident;
            }
        }

        // A bare typedef name used as a type resolved to the dropped alias;
        // after the rename it names a module, so qualify it. Checking the final
        // segment keeps this correct for prefixed paths and leaves an already
        // qualified `FOO::Type` alone.
        let Some(last) = type_path.path.segments.last() else {
            return;
        };
        if self.names.is_renamed_alias(&last.ident.to_string())
            && let Some(ident) = self.ident("Type")
        {
            type_path.path.segments.push(syn::PathSegment {
                ident,
                arguments: syn::PathArguments::None,
            });
        }
    }
}

/// Returns whether `item_mod` is one of bindgen's constified enum modules,
/// identified by an inline body declaring the `Type` alias the variants use.
fn is_constified_enum_module(item_mod: &syn::ItemMod) -> bool {
    item_mod.content.as_ref().is_some_and(|(_, items)| {
        items
            .iter()
            .any(|item| matches!(item, Item::Type(t) if t.ident == "Type"))
    })
}

/// Recognizes `pub use self::_TAG::Type as NAME;` and returns `(_TAG, NAME)`.
fn constified_enum_alias(item_use: &ItemUse) -> Option<(String, String)> {
    let mut segments = Vec::new();
    let mut tree = &item_use.tree;

    while let UseTree::Path(path) = tree {
        let segment = path.ident.to_string();
        if segment != "self" {
            segments.push(segment);
        }
        tree = &path.tree;
    }

    let UseTree::Rename(rename) = tree else {
        return None;
    };
    // Only the `_TAG::Type` shape names a constified enum; anything else is an
    // ordinary re-export.
    if segments.len() != 1 || rename.ident != "Type" {
        return None;
    }
    Some((segments.remove(0), rename.rename.to_string()))
}

/// Returns the name a top-level item binds in the type namespace.
fn top_level_type_name(item: &Item) -> Option<String> {
    match item {
        Item::Struct(s) => Some(s.ident.to_string()),
        Item::Union(u) => Some(u.ident.to_string()),
        Item::Enum(e) => Some(e.ident.to_string()),
        Item::Type(t) => Some(t.ident.to_string()),
        Item::Mod(m) => Some(m.ident.to_string()),
        _ => None,
    }
}
