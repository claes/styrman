pub mod capture;
pub mod desktop;
pub mod device;
pub mod diagnostic;
pub mod journal;
pub mod link;
pub mod live;
pub mod metrics;
pub mod protocol;
pub mod runtime;
pub mod simulator;
pub mod storage;
pub mod training;

pub const BUILD_ID: &str = env!("WATERROWER_BUILD_ID");
pub const SOURCE_SHA256: &str = env!("WATERROWER_SOURCE_SHA256");
