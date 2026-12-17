use std::sync::Arc;

use crate::{core::node_finder::NodeFinder, model::NodeProfile};

/// The local node as other nodes see it.
#[derive(Clone)]
pub struct NodeService {
    node_finder: Arc<NodeFinder>,
}

impl NodeService {
    pub(crate) fn new(node_finder: Arc<NodeFinder>) -> Self {
        Self { node_finder }
    }

    /// The signed NodeProfile that other nodes put in `p2p.bootstrap_nodes` to reach this node.
    pub fn my_node_profile(&self) -> NodeProfile {
        self.node_finder.my_node_profile()
    }
}
