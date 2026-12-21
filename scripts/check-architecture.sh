#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

core="src/policy.rs report/src/view.rs report/src/contract.rs src/evidence.rs src/domain.rs src/verdict.rs src/report.rs src/report/text.rs src/diagnosis.rs src/trace.rs src/send.rs src/mcp.rs"
fail=0

report() {
	if [ -n "$2" ]; then
		echo "$1"
		echo "$2"
		fail=1
	fi
}

report "the core depends on the shell (crate::cli, crate::store, crate::rows, crate::imbh, crate::clickhouse, crate::tempo, crate::cluster, crate::target):" \
	"$(grep -nE 'crate::(input|cli|store|rows|imbh|clickhouse|tempo|aligned|prometheus|cluster|target)' $core || true)"
report "the core depends on an I/O crate (clap, ureq, kube, k8s_openapi, tokio):" \
	"$(grep -nE '^use (clap|ureq|kube|k8s_openapi|tokio)|(clap|ureq|kube|k8s_openapi|tokio)::' $core || true)"
report "the core does I/O (std::net, fs, io, env, process, thread, time, print macros):" \
	"$(grep -nE 'std::(net|fs|io|env|process|thread|time)|e?println!|e?print!|dbg!' $core || true)"
report "src/domain.rs depends on another module of this crate:" \
	"$(grep -nE 'crate::' src/domain.rs || true)"
report "src/verdict.rs depends on a module other than domain:" \
	"$(grep -nE 'crate::' src/verdict.rs | grep -vE 'crate::domain' || true)"
report "src/diagnosis.rs depends on a module other than domain:" \
	"$(grep -nE 'crate::' src/diagnosis.rs | grep -vE 'crate::domain' || true)"
report "src/trace.rs depends on a module other than domain:" \
	"$(grep -nE 'crate::' src/trace.rs | grep -vE 'crate::domain' || true)"
report "src/report/text.rs reads something other than the report, the domain types, and the cleaning rule of trace:" \
	"$(sed '/^#\[cfg(test)\]/,$d' src/report/text.rs | grep -nE 'crate::|serde' | grep -vE 'crate::(domain|trace::clean)' || true)"
report "src/send.rs depends on a module other than domain and verdict:" \
	"$(grep -nE 'crate::' src/send.rs | grep -vE 'crate::(domain|verdict)' || true)"

[ "$fail" -eq 0 ] && echo "architecture: PASS"
exit "$fail"
