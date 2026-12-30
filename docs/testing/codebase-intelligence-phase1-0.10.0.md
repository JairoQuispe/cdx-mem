# Evidencia de Fase 1 de Codebase Intelligence

La Fase 1 implementa `code index`, `code status` y `code context` en Windows. La búsqueda persiste entre procesos y encuentra `latest_pending` primero en `src/memory/retrieval.rs`, líneas 468 a 489, sin analizar archivos durante la consulta.

El candidato 0.10.0 tiene SHA-256 `98db7b7a768b1a3d3952a7aab59e480a3da3d6e2aff376744fe7d70d83054d84`. El paquete declara memoria 6, contexto 2 y worker 2. Compilar el candidato no actualizó la instalación activa de 0.9.0.

Los artefactos se conservan fuera del repositorio en [phase1-0.10.0](C:/PROGRAMACION/codebase-intelligence-evidence/phase1-0.10.0). El [contrato](../reference/codebase-contract.md) detalla estados, límites y exclusiones.

## Requisitos y comprobaciones

| Requisito de Fase 1 | Implementación y evidencia |
|---|---|
| CLI y persistencia | [main.rs](../../src/main.rs), [motor](../../src/memory/codebase.rs) y [aceptación nativa](C:/PROGRAMACION/codebase-intelligence-evidence/phase1-0.10.0/cli-final/result.json). Cada invocación abre un proceso distinto. La consulta de cierre devuelve la definición esperada y `analyzed_files=0`. |
| Migración 5 → 6 | [store.rs](../../src/memory/store.rs) y [pruebas de migración](../../src/memory/branch_store.rs). Cubren base nueva, reapertura, 4 → 6, 5 → 6 y rollback tras una colisión de DDL intermedia. La migración de ramas usa la versión original menor que 5 y la de código menor que 6. |
| Tablas e identidad | Estado, archivos, símbolos y referencias separados del grafo de recuerdos. Se guardan generaciones, rama, commit, política, BLAKE3, rutas, nombres cualificados, clases y líneas. Las consultas nativas rechazan cambios de proyecto, rama, commit y política. |
| Lectura y privacidad | Enumeración Git NUL y comprobación de modos. Tests para rutas sensibles, directorios generados, binarios, enlace Git de modo 120000, junction de Windows y submódulo real de modo 160000. Las comprobaciones se repiten antes de entregar rutas. |
| Parser Rust | [codebase_rust.rs](../../src/memory/codebase_rust.rs), con `syn` y `proc-macro2` directos. Tests de declaraciones, métodos, imports, pruebas, Unicode, CRLF, punteros y omisión de cuerpos, atributos y literales. Rust incompleto conserva ruta y diagnóstico fijo. |
| Purga y escritor anterior | Test `codebase_purge_is_scoped_and_old_snapshot_cannot_repopulate`. Elimina A y conserva B. Rechaza publicar con ticket anterior tanto después de purgar como después de rehabilitar A. No hay cola de indexado en esta fase. |

## Compatibilidad con datos reales de 0.9.0

El [productor](../../scripts/benchmarks/create-memory-v5-fixture.py) ejecutó el binario 0.9.0 congelado en Fase 0 con proyecto, base y perfil desechables. Generó [memory-v5.sqlite3](../../tests/fixtures/memory-v5.sqlite3), con dos recuerdos, fuentes, conceptos, una relación y ámbitos compartido y de rama. No se modificaron filas ni identificadores después de exportar.

La [procedencia](../../tests/fixtures/memory-v5.json) registra el ejecutable antiguo y el SHA de la base `45dc5d400af08d1524d89fc34b6259e0a499d11cdbbfae52807be0e5e82246e2`.

El test `genuine_v090_fixture_preserves_user_tables_when_migrated_to_six` compara siete tablas completas antes y después, además de FTS y claves foráneas. Corre con el inventario de procesos por hilo que ya utilizaban las pruebas de 0.9.0.

En la CLI nativa siguen activos procesos antiguos del usuario. Se comprobó el rechazo de una migración sobre una copia de la fixture, sin cambios en su SHA. [legacy-refusal.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase1-0.10.0/legacy-refusal.json) conserva el error. La migración nativa positiva con esos procesos cerrados queda para una ventana de actualización. No se debilitó el control ni se cerraron procesos del usuario.

## Resultados de verificación

| Comprobación | Resultado |
|---|---|
| Formato | `cargo fmt --all -- --check` aprobado. |
| Suite Rust | 207 pruebas y una del auxiliar de tokens aprobadas con `--test-threads=2`. |
| Última corrección de nombres cualificados | 11 pruebas de índice y parser aprobadas después de corregir módulos hijos llamados `lib.rs` y `main.rs`. El resto de componentes conserva el código de la suite completa anterior. |
| Clippy | `cargo clippy --release --locked --all-targets -- -D warnings` aprobado. |
| Build Windows | `pwsh -NoProfile -File ./build.ps1` aprobado con runtime y relay vinculados por SHA. |
| CLI nativa | 15 grupos aprobados, incluidos proceso nuevo, exclusiones, submódulo, junction, HEAD separado, worktree y copia limpia. |
| Regresión nativa | Protocolo MCP, grafo y ramas aprobados sobre el candidato final. El catálogo MCP conserva nueve herramientas públicas. |
| Launchers | Suites de PowerShell y Node aprobadas. Ambos launchers reales entregan la consulta desde el paquete con esquema 6; [real-launchers.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase1-0.10.0/real-launchers.json) conserva el resultado. |

Los logs `cargo-tests-final-2.log`, `codebase-tests-final.log`, `clippy-final.log`, `build-final.log`, `protocol-final.log`, `graph-final.log` y `branches-final.log` están en el directorio externo.

Una ejecución anterior con paralelismo predeterminado produjo `Busy` en la prueba existente de primera apertura concurrente. Con dos hilos de suite pasó; la prueba conserva sus seis hilos internos. No se aumentó el timeout de producción ni se silenció el error. No se acredita estabilidad con paralelismo sin limitar.

## Delegación y revisión

Tres subagentes implementaron motor, parser y migraciones con empaquetado. El hilo principal integró CLI, pruebas nativas y documentación. Context Mode se utilizó para indexar y consultar fuentes y resumir los logs. El corpus reservado de Fase 0 no se utilizó.

Se reutilizó y supervisó el hilo del proyecto `01a2bd1a-7cbd-7ec3-82c3-8efabc619a69`. La revisión detectó el número incorrecto de parámetros en el INSERT de símbolos y el tratamiento de módulos hijos `lib.rs` y `main.rs`. Ambos se corrigieron con pruebas. La revisión final se conserva en el recibo externo de esta fase.

## Reproducción

Usar una carpeta de artefactos nueva y bases desechables.

```powershell
cargo fmt --all -- --check
cargo test --release --locked --all-targets -- --test-threads=2
cargo clippy --release --locked --all-targets -- -D warnings
pwsh -NoProfile -File ./build.ps1
py -3 -B tests/memory_codebase.py --artifacts C:/PROGRAMACION/codebase-intelligence-evidence/phase1-repeat
py -3 -B tests/memory_protocol.py
py -3 -B tests/memory_graph.py
py -3 -B tests/memory_branches.py
```

La fixture antigua tiene un productor reproducible y su propio manifiesto. Las pruebas de migración y purga usan el aislamiento del harness existente. La CLI distribuida mantiene los controles sobre los procesos reales.

## Límites de esta entrega

El índice es manual. Las ediciones sin commit requieren `code index`. La búsqueda es exacta y los nombres cualificados se derivan de rutas y ámbitos sintácticos. Resolución de llamadas, FTS de código, selección semántica, MCP de código y actualización incremental corresponden a fases posteriores. No se midieron las metas de 100.000 archivos, latencia o recall.

No se instaló el candidato ni se accedió a una base real del usuario. No se ejecutó la batería histórica de instalación ni una prueba manual de GUI.

La revisión automática rechazó la limpieza de la carpeta temporal sintética `C:\Users\Jairo\AppData\Local\Temp\memory-v5-fixture-mnagmlw_` del primer intento del productor con el motivo `blocked by policy`. No se reintentó el borrado. La ejecución final del productor terminó correctamente; ese residuo no pertenece a la fixture versionada.
