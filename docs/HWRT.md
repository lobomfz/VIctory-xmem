### Hardware ray tracing (experimental)

Off by default, and nothing of it runs without `VICTORY_HW_RT=1`: the other
switches here do nothing alone. "Default" is what applies under
`VICTORY_HW_RT=1` when the switch is not set; some are on by default there.

| Setting | Default | Values | Effect |
|---|---|---|---|
| `VICTORY_HW_RT` | unset | 0, 1 | `1`: the translator lifts the traversal loops of the title's ray-tracing programs (its walks of its own structures) to DXR 1.1 ray queries. Only the translator's side exists so far: it is for `victory translate`, which then prints how many programs and loops were lifted and why the others were not, and `victory run` refuses the switch. Changes the translations, so they are cached apart from those made without it |
| `VICTORY_HW_RT_LIFT` | `1` | 0, 1 | Diagnostic. `0`: the traversal loops are found and counted but none is lifted, and every program keeps its software walk. Changes the translations when `0` |
| `VICTORY_HW_RT_WHY` | unset | 1, 2, 3 | Diagnostic, for `victory translate`. Any value but `0` prints to stderr each traversal loop lifted or left on the software walk and why, and where a lifted loop could not be emitted. `2` adds the values that leave a loop, the proofs tried for them and the structure loads not handled; `3` adds the lane-mask joins filled in after a lift |
