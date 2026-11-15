Verbatim copies from sbstndalton/noevia @ ad9329a6 (test oracles only, never run in production from here):
- `sidecar-restart-alert.sh` and `test-sidecar-restart-alert.sh` (deploy/tools, last changed c7b8420d)
- `remote-services.sh` (deploy/tools; identical to bins/remote-services/tests/parity/remote-services.sh)
The differential in `tests/differential.rs` runs the script with bash beside the binary, both with the same PATH
stubs for docker, notify and curl.
