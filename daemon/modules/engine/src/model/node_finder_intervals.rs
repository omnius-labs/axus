/// How often NodeFinder's workers run. Tests shorten them; production keeps the defaults.
#[derive(Debug, Clone)]
pub struct NodeFinderIntervals {
    pub connect: std::time::Duration,
    pub compute: std::time::Duration,
    pub communicate: std::time::Duration,
    /// How often the wanted AssetKeys are looked up again.
    pub lookup: std::time::Duration,
}

impl NodeFinderIntervals {
    pub fn receive_timeout(&self) -> std::time::Duration {
        self.communicate * 3
    }
}

impl Default for NodeFinderIntervals {
    fn default() -> Self {
        Self {
            connect: std::time::Duration::from_secs(20),
            compute: std::time::Duration::from_secs(60),
            communicate: std::time::Duration::from_secs(20),
            lookup: std::time::Duration::from_secs(10),
        }
    }
}
