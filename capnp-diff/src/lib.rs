//! Differential tests: this crate builds the same schema with the fork's generator
//! (against the fork's runtime) and with upstream's generator (against upstream's
//! runtime), so seeded tests can compare wire output byte for byte.

#![forbid(unsafe_code)]

pub mod fork {
    #![allow(clippy::all, unreachable_pub)]

    pub mod diff_capnp {
        include!(concat!(env!("OUT_DIR"), "/fork_capnp.rs"));
    }
}

pub mod fill;

pub mod upstream {
    #![allow(clippy::all, unreachable_pub, dead_code)]

    pub mod diff_capnp {
        include!(concat!(env!("OUT_DIR"), "/upstream_capnp.rs"));
    }
}
