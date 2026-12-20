# DC-3 CXL reference topology (A7.3b)

Structural reference for Host + CXL memory/device domains and an external
simulator-domain boundary. CXL protocols, HDM windows, IDE/TSP and the
external transport are declarations/interfaces only in A7.3b; runtime
boundaries are deterministic test doubles and no external simulator process
is launched. Validated/listed by `./run.sh test a7-external-boundaries`.
