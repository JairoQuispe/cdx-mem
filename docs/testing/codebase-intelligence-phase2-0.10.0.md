# Evidencia de Fase 2 de Codebase Intelligence

La Fase 2 incorpora `code impact ARCHIVO --symbol NOMBRE` a la CLI de 0.10.0. El grafo persistido devuelve llamadores directos y caminos de hasta dos saltos, separa importaciones y referencias por nombre y conserva la incertidumbre cuando no puede demostrar el destino. Las pruebas sugeridas indican proximidad, no cobertura.

El candidato final tiene SHA-256 `f88c3ec169a6a1f9442b208a55ca9df0311f1b3633aa206e84b4e41b0e237081`, coincidente entre el ejecutable compilado, los metadatos del paquete y las suites nativas. Declara versión 0.10.0, memoria 6, contexto 2 y worker 2. La instalación activa no se actualizó.

Los artefactos se conservan fuera del repositorio en [phase2-0.10.0](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0). El [contrato](../reference/codebase-contract.md) describe estados, privacidad, límites y compatibilidad.

## Requisitos y comprobaciones

| Checklist de Fase 2 | Implementación y comprobación |
|---|---|
| Mapa por crate y origen de referencias | [Parser](../../src/memory/codebase_rust.rs) y [grafo](../../src/memory/codebase_graph.rs). Módulos normales, inline y `#[path]`, imports agrupados, alias, reexports y rutas `crate/self/super`. Cargo metadata offline con raíces personalizadas y paquetes de workspace; fallback convencional si no está disponible. Cada referencia conserva archivo, línea y ordinal del llamador. Las identidades separan paquetes, clases de target y archivos reutilizados por módulos distintos. |
| Resolución inequívoca e incertidumbre | La [aceptación nativa](../../tests/memory_codebase_impact.py) contrasta los consumidores con un oráculo explícito. Incluye homónimos, funciones en una misma línea, métodos sin tipo, macros opacas, bindings locales, imports externos y genéricos. Un valor de función aparece en `name_references`, sin convertirse en llamada. Las recomendaciones llevan `reason: proximity`. |
| Consulta inversa acotada | [CLI](../../src/main.rs) y [motor](../../src/memory/codebase.rs). Profundidad 1–2, ciclos deduplicados por identidad, máximo 256 aristas examinadas, 64 nodos, 20 resultados por categoría y 64 KiB de respuesta. Una fixture de 300 llamadores verifica el presupuesto y `truncated`. La construcción también acota contextos, símbolos, referencias y expansión de alias. |

## Cierre sobre el repositorio real

La suite extrae una copia limpia del commit base con Git, indexa en un perfil desechable y consulta desde otro proceso:

```powershell
cdx-mem --db C:/ruta/temporal.sqlite3 --project C:/ruta/copia-limpia code index
cdx-mem --db C:/ruta/temporal.sqlite3 --project C:/ruta/copia-limpia code impact src/memory/retrieval.rs --symbol latest_pending --depth 2 --limit 20
```

El resultado señala `handle_with_switches` en `src/memory/context.rs`, línea 594, como llamador directo y recomienda `startup_reserves_one_title_for_the_latest_visible_pending` por proximidad. Devuelve `analyzed_files=0`. La consulta adicional de `src/memory/graph.rs::purge` encuentra el consumidor en `lifecycle.rs` a través del módulo cargado con `#[path]` en `store.rs`.

El mismo cierre pasa omitiendo `--depth` y `--limit`, con los valores por defecto; [closure-defaults-final.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/closure-defaults-final.json) conserva la respuesta.

Las fixtures con dos funciones homónimas, alias y un ciclo verifican que el recorrido termina sin seleccionar destinos arbitrarios. Una fixture reutiliza el mismo archivo bajo `left::worker` y `right::worker`; el segundo salto permanece en el módulo correspondiente.

## Resultados de verificación

| Comprobación | Resultado |
|---|---|
| Formato | `cargo fmt --all -- --check` aprobado. |
| Suite Rust final | 224 pruebas y una del auxiliar de tokens aprobadas; cero fallos y cero omitidas, con dos hilos de suite. Incluye regresiones de dependencias por identidad y nombre de biblioteca, imports locales, genéricos, funciones anidadas, presupuestos y truncamiento. |
| Clippy | `cargo clippy --release --locked --all-targets -- -D warnings` aprobado. |
| Build Windows | `pwsh -NoProfile -File ./build.ps1` aprobado; binario y relay vinculados por SHA. |
| Impacto nativo | 33 grupos aprobados; [result.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/cli-final/result.json). Cada llamada abre otro proceso. Incluye biblioteca `public_api` de paquete `dep-pkg`, target `rlib` y consumidores con y sin rename. |
| Regresión Fase 1 | 15 grupos aprobados; [result.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/phase1-regression-final/result.json). |
| Regresión de memoria | Protocolo MCP: 13 grupos; grafo: 12; ramas: 15. Todos aprobados con el candidato final. |
| Launchers reales | PowerShell 5.1 y Node devuelven el impacto de `latest_pending` desde el paquete en un perfil aislado; [real-launchers-final.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/real-launchers-final.json). |

Los hashes de las fuentes definitivas están en [source-final.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/source-final.json). La ejecución completa se conserva en `cargo-tests-closed.log`, el formato en `fmt-closed.log` y Clippy en `clippy-closed.log`.

`build-closed.log`, `cli-final.log`, `phase1-regression-final.log`, `protocol-closed.log`, `graph-closed.log` y `branches-closed.log` conservan las ejecuciones nativas. Los artefactos con sufijos anteriores corresponden a candidatos intermedios y no sustituyen esta validación final.

La [auditoría final](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/audit-final.json) contrasta el SHA de todas las suites y el paquete, los 33 hashes de fuentes sin cambios y los tres checks de Fase 2. La salida completa del grafo se conserva en [graph-result-final.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/graph-result-final.json).

## Persistencia, privacidad y compatibilidad

El esquema global permanece en 6. El caché aditivo de aristas tiene versión propia 2 y se publica en la misma transacción que el snapshot. Se conserva el ticket de ciclo de vida y se revalida proyecto, rama, commit y política. Las consultas vuelven a comprobar exclusiones y rutas regulares antes de entregar resultados.

Las tablas de un índice anterior de Fase 1 siguen sirviendo contexto; impacto devuelve `needs_reindex` sin ejecutar DDL. Reindexar incorpora el grafo. Las pruebas verifican la purga aislada por proyecto y que un escritor anterior no pueda repoblarlo después de purgar o rehabilitar.

Cargo metadata se ejecuta fuera de la configuración local del repositorio, offline y sin resolver dependencias externas. Las pruebas dejan wrappers centinela en configuración y variables de entorno y comparan el lockfile: no se invocan los wrappers ni se modifica `Cargo.lock`. Las dependencias locales se enlazan por manifiesto y no solo por nombre.

## Delegación y revisión

Se delegaron parser, grafo y aceptación nativa a tres subagentes Codex. El hilo principal integró persistencia, CLI, purga, documentación y verificaciones. Context Mode se utilizó para consultar fuentes y resumir logs; el [registro de uso](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/context-mode.json) identifica fuentes y herramientas. El corpus reservado de Fase 0 no se abrió ni se utilizó para ajustar resolución.

Se reutilizó y supervisó el hilo del proyecto `01a2bd1a-7cbd-7ec3-82c3-8efabc619a69`. La revisión detectó falsos positivos por imports locales, bindings genéricos o módulos locales, dependencias homónimas y dos problemas de límites. Una segunda pasada añadió los ámbitos heredados por funciones anidadas, nombres de bibliotecas distintos del paquete y targets `rlib`. Se corrigieron con regresiones; los ámbitos locales de bloque no modelados se mantienen inciertos de forma conservadora.

La revisión estática final cerró los hallazgos y no detectó defectos materiales pendientes. Su [recibo público](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/review-static-final.json) separa la revisión del código de las pruebas ejecutadas por el hilo principal.

El [recibo de cierre](C:/PROGRAMACION/codebase-intelligence-evidence/phase2-0.10.0/review-final.json) confirma la coherencia de hashes, logs y tres casillas del plan, sin discrepancias. El revisor comprobó artefactos; no ejecutó Cargo ni abrió el corpus reservado.

## Reproducción

Usar carpetas de artefactos nuevas y bases desechables.

```powershell
cargo fmt --all -- --check
cargo test --release --locked --all-targets -- --test-threads=2
cargo clippy --release --locked --all-targets -- -D warnings
pwsh -NoProfile -File ./build.ps1
py -3 -B tests/memory_codebase_impact.py --artifacts C:/PROGRAMACION/codebase-intelligence-evidence/phase2-repeat
py -3 -B tests/memory_codebase.py --artifacts C:/PROGRAMACION/codebase-intelligence-evidence/phase1-regression-repeat
py -3 -B tests/memory_protocol.py
py -3 -B tests/memory_graph.py
py -3 -B tests/memory_branches.py
```

`build.ps1 -Test` incluye ambas suites de código. La comprobación de esta fase ejecuta los componentes indicados por separado para conservar sus logs. La prueba Rust de apertura concurrente mantiene sus seis hilos internos; el conjunto se ejecuta con dos hilos de suite, como en Fase 1.

## Límites de esta entrega

El índice sigue siendo manual. Las ediciones sin commit requieren `code index`. El análisis no infiere tipos ni expande macros; el fallback sin Cargo resuelve menos vínculos y lo declara en `roots_source`. FTS de código, selección por tarea, MCP de código y actualización incremental pertenecen a las fases siguientes. No se acreditan todavía las metas de recall, 100.000 archivos o latencia de Fase 6.

No se instaló el candidato ni se abrió una base real del usuario. El catálogo MCP conserva nueve herramientas públicas. La migración nativa positiva desde una instalación antigua con todos sus clientes cerrados y las pruebas manuales de GUI siguen fuera de esta validación.
