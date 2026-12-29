/// The name the program shows. The file with the saved servers has its name in `store`, which must
/// also know the former one, or it would not find them any more.
pub const APP_NAME: &str = "ShellHero";

pub mod import;
pub mod keys;
pub mod live;
pub mod pacer;
pub mod ssh;
pub mod store;
pub mod term;
