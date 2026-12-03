mod net;
#[path = "renamed.rs"]
mod extra;
use crate::net::{http::{request as send}, *};
use math_lib::double;
use std::fmt;
fn main() {
    net::http::request();
    send();
    retry();
    double(2);
    extra::extra();
    obj.retry();
    duplicate();
    trace!(ignored());
}
