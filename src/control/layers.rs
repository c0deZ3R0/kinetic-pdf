//! Layer contract - list, create, change, select, move and delete markup layers.
//!
//! Plain request and reply data for the layers area. Layers are named by id (as
//! listed) or by path (`Folder/Name`). Every change is one undoable edit, as the
//! Layers panel makes it. Moving markups between layers is `markups` `edit` with
//! `layer`; it is not repeated here.
//!
//! PATH: src/control/layers.rs
//! CONSUMED BY: src/app/control/layers.rs (execution), src/mcp/layers.rs (tools),
//! src/control/mod.rs (wire format)
use super::Paging;
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Layers per `list` reply when no limit is given.
pub const DEFAULT_LAYERS: u32 = 200;
/// Largest `limit` for `list`.
pub const MAX_LAYERS: u32 = 1000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// List layers front first, as the Layers panel shows them, with how many
    /// markups and pins each holds. Pages of `limit` (default 200, max 1000).
    List {
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Add a layer at the front of `parent` (or the top level). A name already
    /// used there gets a number. Returns its id.
    Create {
        /// At most 256 bytes; a `/` in it becomes `-`, since `/` separates a path.
        name: String,
        /// Layer id or path to create it inside.
        #[serde(default)]
        parent: Option<String>,
        /// Also make it the layer new markups go on.
        #[serde(default)]
        select: bool,
    },
    /// Rename, show or hide, lock or unlock, or recolour one layer, as one
    /// undoable edit. Hiding or locking a layer lets go of anything picked out on it.
    Update {
        /// Layer id or path.
        layer: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        visible: Option<bool>,
        #[serde(default)]
        locked: Option<bool>,
        /// RGB from 0 to 1, used to tell layers apart in lists; changes nothing drawn.
        #[serde(default)]
        colour: Option<[f32; 3]>,
        /// Remove the layer's colour.
        #[serde(default)]
        clear_colour: bool,
    },
    /// Make this the layer new markups go on. Not a document edit.
    Select {
        /// Layer id or path.
        layer: String,
    },
    /// Put a layer, with what is inside it, in front of, behind or inside
    /// another, as dragging it in the Layers panel does. The default layer stays
    /// at the top level; a layer cannot go inside itself.
    Move {
        /// Layer id or path to move.
        layer: String,
        to: Placement,
    },
    /// Delete a layer. Its markups and pins move, in their order, in front on the
    /// layer it was inside (or the default layer); layers inside it move out to
    /// where it was. The default layer cannot be deleted. Needs `confirm: true`.
    Delete {
        /// Layer id or path.
        layer: String,
        #[serde(default)]
        confirm: bool,
    },
}

impl Request {
    /// Writes need the latest document target and may be wrapped in `once`.
    /// Choosing the active layer is not a document edit.
    pub fn mutates(&self) -> bool {
        matches!(self, Request::Create { .. } | Request::Update { .. } | Request::Move { .. } | Request::Delete { .. })
    }
}

/// Where a moved layer goes, relative to another layer (id or path).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "position", content = "layer", rename_all = "snake_case")]
pub enum Placement {
    /// In front of it, beside it.
    Above(String),
    /// Behind it, beside it.
    Below(String),
    /// Inside it, in front of what is there.
    Into(String),
}

/// One listed layer.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Layer {
    pub id: String,
    pub name: String,
    pub path: String,
    /// The layer it is inside, by id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// How many folders it is inside.
    pub depth: usize,
    pub visible: bool,
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<[f32; 3]>,
    /// New markups go on this layer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active: bool,
    /// Measurements, shapes and text boxes on it.
    pub markups: usize,
    pub pins: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Listed { layers: Vec<Layer>, paging: Paging },
    /// The layer created, changed, selected or moved, by id.
    Created { id: String },
    Updated { id: String },
    Selected { id: String },
    Moved { id: String },
    /// What the deleted layer held, and the layer it went to (by path).
    Deleted { id: String, markups: usize, pins: usize, moved_to: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_parse_strictly_and_selection_is_not_a_write() {
        let parse = |value| serde_json::from_value::<Request>(value);
        let moved = parse(serde_json::json!({"operation": "move", "layer": "A", "to": {"position": "into", "layer": "B"}})).unwrap();
        assert!(matches!(moved, Request::Move { to: Placement::Into(ref b), .. } if b == "B") && moved.mutates());
        assert!(parse(serde_json::json!({"operation": "update", "layer": "A", "visibel": false})).is_err());
        assert!(!parse(serde_json::json!({"operation": "select", "layer": "A"})).unwrap().mutates());
        assert!(!parse(serde_json::json!({"operation": "list"})).unwrap().mutates());
    }
}
