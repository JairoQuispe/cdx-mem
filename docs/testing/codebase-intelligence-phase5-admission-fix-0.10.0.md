# Corrección de la omisión de pistas · Fase 5 de 0.10.0

Se corrigió la pérdida de la solicitud de índice después de admitir `SessionStart`. La captura y la solicitud se confirman ahora en la misma transacción. La regresión que fallaba con el binario anterior pasa con la corrección, sin reintentos.

## Causa demostrada

El hook guardaba el evento y después intentaba encolar el trabajo en otra transacción, compartiendo el presupuesto original de admisión de un segundo. Si la captura consumía ese presupuesto, el evento quedaba confirmado pero faltaban la actividad de código de la sesión y su solicitud. El waiter agotaba sus doce segundos; el primer prompt volvía a encolar el trabajo cuando ya era tarde para sus pistas.

La ejecución histórica `native-context-2` registró `codebase_enqueue_failed` junto a ese `SessionStart`. La [investigación causal](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/causal-analysis-original.json) y la [comparación reproducible](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/admission-before-after.json) aíslan el mecanismo. El motivo concreto que retrasó aquella captura histórica no se infiere de estos datos; tampoco se atribuye el fallo al guard de consulta de 50 ms.

## Corrección

- La admisión de hooks usa el mismo ticket y la misma transacción para captura, actividad y solicitud de código. El worker arranca después del commit.
- Un savepoint aísla errores opcionales de configuración o caché y conserva la captura. `Busy`, conflictos y fallos al revertir abortan la transacción completa. Se mantienen los guards de actor, purga y generaciones.
- Un duplicado válido también puede reparar una solicitud ausente; un fingerprint conflictivo no encola trabajo. Los metadatos de código no alteran el cuerpo ni los IDs de captura.
- Se conservan los presupuestos existentes y la consulta acotada. El waiter de pruebas registra inicio, disponibilidad y timeout; los positivos nativos exigen una disponibilidad observada.

## Prueba roja y verde

El mismo [test permanente](../../tests/memory_codebase_admission.py), SHA `8fd15da08ba94c4753ec057196c515eeccb8a63123496a940276a12f19451d58`, se ejecutó contra ambos binarios. Usa MCP y worker reales, un monitor con snapshots SQLite coherentes y una demora inducida dentro de la captura. No modifica estados de disponibilidad para hacer pasar la prueba.

| Resultado | Original `a54c1c41…` | Corregido `fea3d220…` |
|---|---|---|
| Control | Evento, actor y solicitud presentes; 3 pistas | Igual; 3 pistas |
| Captura demorada | Evento confirmado, actor ausente, secuencia 1→1 | Evento y actor presentes; secuencia 1→2 |
| Waiter | Exit 1; agotó el plazo | Exit 0 en los tres casos demorados |
| Primer prompt | 0 pistas; repara el encolado 1→2 | 3 pistas; conserva 2→2 sin reparación |
| Snapshots con evento sin actor/solicitud | 201 | 0 en los cuatro casos |
| Ejecución del test | Exit 1 en la primera demora | Exit 0: control y tres demoras predeclaradas, sin retries |

Las demoras corregidas midieron 1.571, 1.614 y 1.612 ms: cruzan el presupuesto de admisión y permanecen por debajo del timeout de dos segundos del hook. El ping posterior funcionó y las cuatro fixtures terminaron sin workers, locks ni clientes activos. La calibración emplea el mismo algoritmo y objetivo de 1,2 s; ajusta las iteraciones a la máquina. Estos tiempos son inyección de fallo, no una medición de latencia del producto.

## Validación del candidato corregido

Binario y paquete: `fea3d220e7967ade2b764a4b4818b80ec3768119f6d732a3347fc0c11b071fcc`. [Manifiesto de 44 archivos](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/source-1.json).

| Comprobación | Resultado |
|---|---|
| Rust, todos los targets | 277 pruebas y una del ejemplo, exit 0. [Log](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/rust-all-1.log). |
| Formato, Clippy, release y paquete | Correctos; Clippy con `-D warnings`. [Clippy](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/clippy-1.log). |
| CLI/MCP de código | 84 comprobaciones, tres exits 0. [Resumen](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/core-regression-summary-1.json). |
| Captura, worker y cola incremental | 10 comprobaciones de captura y 3 opt-outs, 16 de worker y 40 de incremental; exits 0 y limpieza verificada. [Evidencia](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/capture-worker-incremental-proof-1.json). |
| Codex con proveedor local simulado | 31 conversaciones, 39 peticiones y 21 comprobaciones de código, en una ejecución sin retries. [Resultado](../../../codebase-intelligence-evidence/phase5-hint-omission-0.10.0/native-context-fixed-1/result.json). |

## Checklist de cierre

- [x] Reproducir el defecto con el binario anterior y conservar su resultado fallido.
- [x] Cerrar el intervalo entre captura y encolado sin alargar los presupuestos.
- [x] Validar el control y las tres demoras con el mismo test, sin reintentos.
- [x] Revalidar captura, worker, consultas y entrega al proveedor nativo.

No se instaló el candidato en el perfil real ni se repitió el wrapper completo `build.ps1 -Test` o el ensayo 10k→100k. La regresión incremental pequeña conserva su pausa artificial de dos segundos. La prueba focal es MCP directo; las 31 conversaciones cubren por separado la recepción en el proveedor simulado. Las abstenciones previstas ante un índice ocupado, atrasado o incompleto siguen vigentes. La Fase 6 y su corpus reservado permanecen pendientes.
