module ghosthand/core

go 1.23.0

require (
	ghosthand/chrome-extension v0.0.0
	ghosthand/launcher v0.0.0
	ghosthand/proto v0.0.0
	github.com/Microsoft/go-winio v0.6.2
	github.com/coder/websocket v1.8.14
	go.etcd.io/bbolt v1.3.11
	golang.org/x/sys v0.28.0
	golang.org/x/text v0.21.0
	gopkg.in/natefinch/lumberjack.v2 v2.2.1
)

require (
	github.com/dlclark/regexp2 v1.11.4 // indirect
	github.com/dop251/goja v0.0.0-20250630131328-58d95d85e994 // indirect
	github.com/go-sourcemap/sourcemap v2.1.3+incompatible // indirect
	github.com/google/pprof v0.0.0-20230207041349-798e818bf904 // indirect
	golang.org/x/crypto v0.31.0 // indirect
)

replace ghosthand/launcher => ../launcher
replace ghosthand/chrome-extension => ../chrome-extension
replace ghosthand/proto => ../../proto
replace github.com/dop251/goja => ../../proto/third_party/goja
