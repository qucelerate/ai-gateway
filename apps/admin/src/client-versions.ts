// The client library versions the console's code snippets install. A client
// carries the version of the release that last changed it, which is its
// registry's latest, so these are not always the gateway's own version;
// clients/release/release.py bump writes all four lines (the Go module's is
// v0.YYYYMM.PATCH: a Go module cannot have a major version of 2 or more
// without a path suffix).
export const PYTHON_CLIENT_VERSION = '2026.12.22';
export const RUST_CLIENT_VERSION = '2026.12.22';
export const JAVA_CLIENT_VERSION = '2026.12.23';
export const GO_MODULE_VERSION = 'v0.202612.22';
