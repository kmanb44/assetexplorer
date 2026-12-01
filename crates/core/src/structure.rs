//! Class structures: the type-tree layout of every class used in a catalog,
//! grouped by Unity version (the "Asset Classes" view).

use crate::asset_file::class_name;
use crate::error::{Error, Result};
use crate::inspect::Catalog;
use crate::progress::Progress;
use rabex::typetree::TypeTreeNode;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// `m_MetaFlag` bit meaning "align to 4 bytes after this field".
const ALIGN_FLAG: i32 = 0x4000;

/// One class's field layout, as described by its type tree.
#[derive(Debug, Clone, Serialize)]
pub struct ClassStructure {
    pub unity_version: String,
    pub class_id: i32,
    pub class_name: String,
    /// Number of objects of this class (in files with this Unity version).
    pub object_count: usize,
    /// Indented dump: one field per line, `type name size [aligned]`.
    pub tree: String,
}

/// The type-tree layout of every class used in `catalog`, one entry per
/// (Unity version, class). Classes whose type tree cannot be found (stripped
/// builds without a matching database) are listed with an explanatory tree.
pub fn class_structures(catalog: &Catalog, progress: &Progress) -> Result<Vec<ClassStructure>> {
    progress.start_stage("Reading class structures", catalog.files.len() as u64);
    let mut out: BTreeMap<(String, i32), ClassStructure> = BTreeMap::new();
    for file in &catalog.files {
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let version = file.unity_version().unwrap_or_else(|| "unknown".into());
        for info in file.objects() {
            let class_id = info.m_ClassID.0;
            if let Some(existing) = out.get_mut(&(version.clone(), class_id)) {
                existing.object_count += 1;
                continue;
            }
            let tree = match file.type_tree(info) {
                Ok(tt) => format_tree(&tt),
                Err(e) => format!("(no type tree available: {e})"),
            };
            out.insert(
                (version.clone(), class_id),
                ClassStructure {
                    unity_version: version.clone(),
                    class_id,
                    class_name: class_name(class_id),
                    object_count: 1,
                    tree,
                },
            );
        }
        progress.advance();
    }
    Ok(out.into_values().collect())
}

/// Render a type tree as indented text, one field per line.
pub fn format_tree(root: &TypeTreeNode) -> String {
    let mut s = String::new();
    write_node(&mut s, root, 0);
    s
}

fn write_node(s: &mut String, node: &TypeTreeNode, depth: usize) {
    let aligned = node.m_MetaFlag.is_some_and(|f| f & ALIGN_FLAG != 0);
    let _ = writeln!(
        s,
        "{:indent$}{} {} {}{}",
        "",
        node.m_Type,
        node.m_Name,
        node.m_ByteSize,
        if aligned { " aligned" } else { "" },
        indent = depth * 4
    );
    for child in &node.children {
        write_node(s, child, depth + 1);
    }
}
