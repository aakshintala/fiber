//! Allocation measurements need the counting allocator, unlike the other tools tests.

#[global_allocator]
static ALLOC: fakes::alloc::Counting = fakes::alloc::Counting;

mod web_fetch_bounded;
mod web_fetch_copies;
