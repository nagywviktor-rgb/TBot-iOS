// Explicit source choices. Route::Lan is the only route that allows a
// private destination without a separately permitted hostname or AList.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    Direct,
    Proxy,
    Lan,
}
