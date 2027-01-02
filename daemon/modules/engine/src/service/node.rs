use std::sync::Arc;

use crate::{core::node::node_finder::NodeFinder, model::NodeProfile};

/// Shows this node to the operator and to the nodes that bootstrap from it.
pub struct NodeService {
    pub(super) node_finder: Arc<NodeFinder>,
}

impl NodeService {
    /// The signed profile other nodes reach this node with.
    pub fn my_node_profile(&self) -> NodeProfile {
        self.node_finder.my_node_profile()
    }
}
