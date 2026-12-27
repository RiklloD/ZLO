//! Failure-summary data.
//!
//! This module owns the **category vocabulary** ([`categories`]) and the
//! **category to summary tables** ([`summary`]) that turn a failed run into a
//! user-facing sentence. They live here so the product projection can read them
//! without depending on the runner. They are pure data; the classifiers that
//! *assign* a category stay with the producer.

pub mod categories;
pub mod summary;
