module ghosthand/proto

// The pinned Goja source adds an opt-in JavaScript RangeError for the music sandbox.
replace github.com/dop251/goja => ./third_party/goja

go 1.23.0

require (
 github.com/coder/websocket v1.8.14
 github.com/dop251/goja v0.0.0-20250630131328-58d95d85e994
 golang.org/x/crypto v0.31.0
)

require (
 github.com/dlclark/regexp2 v1.11.4 // indirect
 github.com/go-sourcemap/sourcemap v2.1.3+incompatible // indirect
 github.com/google/pprof v0.0.0-20230207041349-798e818bf904 // indirect
 golang.org/x/sys v0.28.0 // indirect
 golang.org/x/text v0.21.0 // indirect
)
