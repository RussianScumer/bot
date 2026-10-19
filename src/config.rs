use anyhow::Result;
use chrono::prelude::*;
use chrono_tz::Tz;

struct Config {
    id: i64,
    time: NaiveTime,
    timezone: Tz,
    minutes: u64,
}

impl Config {
    pub fn from_env() -> Result<Config> {}
}
