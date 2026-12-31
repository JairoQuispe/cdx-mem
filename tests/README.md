# Pruebas

Tras compilar, `py -3 -B tests/memory_remote_update.py` comprueba las actualizaciones en un perfil temporal. Usa el paquete real y sustituye GitHub, la CLI de Codex y las llamadas de mantenimiento en una copia del gestor. Verifica que consultar no descargue el ZIP, que no se reinstale ni se retroceda, que se respeten los plugins desactivados y que se rechacen versiones preliminares, orígenes inesperados, huellas incorrectas y rutas externas. Simula el bloqueo por clientes activos y la activación correcta. `tests/memory_package.py` comprueba que Codex instale todas las skills.

En 0.11.1, `py -3 -B tests/memory_runtime_integrity.py` comprueba en un perfil temporal la pérdida o alteración de los ejecutables. `tests/memory_launcher.ps1` prueba también la ausencia del ejecutable instalado con la copia externa intacta. El grupo `positive` de `tests/memory_observer_e2e.py` comprueba que fallar la validación del proveedor no cambia la política ni la época.

Las [notas de 0.11.0](../docs/testing/release-0.11.0.md) registran el artefacto, la validación de publicación y sus límites. `build.ps1 -Test` ejecuta la suite integrada sobre el paquete generado.

Las pruebas de lifecycle requieren cerrar los clientes de versiones anteriores de cdx-mem. La protección de migración puede bloquearlas incluso con una base temporal si no puede atribuir esos procesos a un ámbito compatible.

`py -3 -B tests/memory_codebase_languages.py` prueba las configuraciones reales de Odoo y escritorio, claves/tipos/rutas JSON, PowerShell, Markdown, Java, C# y MSBuild por CLI y MCP. Comprueba privacidad, exclusiones, cambios incrementales y reconstrucción de cachés de hechos versiones 1 y 2. Las fixtures de escala siguen contando exactamente los archivos generados; Rust, JSON y Markdown cuentan como analizados. Un ensayo de 64 archivos verifica funcionamiento y no acredita escala 10k/100k.

Codebase Intelligence se comprueba con `py -3 -B tests/memory_codebase.py`: `--suite quick` es el valor por defecto. Conserva las 15 comprobaciones de CLI y añade un smoke de MCP, hooks, compactación e incrementalidad de 0 y 3 archivos, contrastado con una reconstrucción limpia. La fixture `fixtures/memory-v5.sqlite3` fue creada con el ejecutable real 0.9.0; su procedencia está en el JSON contiguo. Las pruebas Rust verifican su migración conservando datos y relaciones.

La Fase 2 se comprueba con `py -3 -B tests/memory_codebase_impact.py`. Usa Git y Cargo reales, invocaciones CLI independientes y una copia limpia del commit base para verificar el cierre de `latest_pending`. Cubre módulos, alias, homónimos, incertidumbre, dos saltos, ciclos, presupuestos y compatibilidad con cachés de Fase 1. Acepta `--binary` y una carpeta nueva con `--artifacts`; no consume modelos. El [informe de Fase 2](../docs/testing/codebase-intelligence-phase2-0.10.0.md) registra la evidencia final.

La Fase 3 se comprueba con `py -3 -B tests/memory_codebase_context.py`: compara CLI y MCP, FTS, asociaciones vigentes, correcciones, olvido y cambios de rama. `memory_progressive.py` prueba además conversaciones Codex nuevas con un proveedor local simulado; `memory_evaluation_isolation.py` y `memory_schema_cost.py` comprueban aislamiento y exposición del catálogo de diez herramientas públicas. No usan modelos reales ni cuota. El [informe de Fase 3](../docs/testing/codebase-intelligence-phase3-0.10.0.md) conserva sus resultados.

La Fase 4 se comprueba con `py -3 -B tests/memory_codebase_incremental.py --artifacts <carpeta-nueva>`. Ejecuta primero 10.000 archivos y después 100.000; usa Git, CLI, MCP y el worker reales en proyectos y perfiles desechables. Comprueba contadores de análisis, cambios externos, borrado, renombrado, ramas con MCP abierto y recuperación tras interrumpir un lote, comparando archivos, símbolos, enlaces y FTS con un índice nuevo. `--sizes 64` sirve para depurar el ensayo y no cumple el cierre de escala. El [informe de Fase 4](../docs/testing/codebase-intelligence-phase4-0.10.0.md) registra la evidencia.

El arnés reforzado añade un monitor SQLite de solo lectura cada 100 ms, independiente de la latencia de CLI, que conserva fallos de identidad, heartbeat y continuidad de observación. Exige además un prompt durable en menos de dos segundos durante una publicación todavía incompleta. Sus autocomprobaciones no sustituyen el ensayo nativo de 10k→100k ni acreditan un pase del candidato por sí solas.

La Fase 5 se comprueba con `py -3 -B tests/memory_context_e2e.py --binary target/release/cdx-mem.exe --artifacts <carpeta-nueva>`. Verifica las pistas en las peticiones recibidas por el proveedor local simulado, el presupuesto compartido, compactación, reanudación, desactivación y exclusiones posteriores al índice. Los casos positivos preparan un snapshot listo mediante una espera de solo lectura en el paquete desechable; otro caso verifica que una sesión con actualización pendiente continúa sin pistas. La base ocupada se prueba con una conexión MCP persistente ya inicializada y un ping posterior. `py -3 -B tests/memory_codebase_autocontext.py --self-check` comprueba los validadores del arnés sin sustituir la ejecución nativa.

La regresión de admisión se ejecuta con `py -3 -B tests/memory_codebase_admission.py --binary target/release/cdx-mem.exe --artifacts <carpeta-nueva>`. Usa MCP y worker reales, un control y tres demoras SQLite predefinidas en fixtures desechables. Comprueba que, al agotarse el presupuesto durante la captura, el evento y la solicitud de índice ya están confirmados juntos, la espera de índice termina correctamente y el primer prompt recibe tres pistas. Las demoras son una inyección de fallo calibrada, no una medida de latencia del producto. El waiter nativo registra su resultado y los positivos exigen que haya observado un índice listo.

El canal local de hooks de Windows se comprueba con `py -3 -B tests/memory_worker_ipc.py --binary target/release/cdx-mem.exe --artifacts <carpeta-nueva>`. Forma parte de `build.ps1 -Test`. Usa únicamente workers, bases y perfiles propios: exige entregas sin crear un proceso Rust por hook, permisos privados, rechazo de tramas inválidas, rollback de contexto sin ACK, tickets y ownership retenidos, y fallback sin reactivar un worker detenido. Sus tiempos de componentes no sustituyen la medición de veinte sesiones nativas con el comando completo.

Para repetir la validación de Fase 1 en Windows se usó `cargo test --release --locked --all-targets -- --test-threads=2`. La prueba de apertura concurrente conserva sus seis hilos internos. El [informe](../docs/testing/codebase-intelligence-phase1-0.10.0.md) registra resultados y límites.

Desde la raíz del proyecto, `pwsh -NoProfile -File ./build.ps1 -Test` compila, empaqueta y ejecuta las comprobaciones de formato, Clippy, pruebas Rust y suites de integración. La regresión incremental integrada usa 64 archivos y conserva sus comprobaciones funcionales; la cualificación de 10k/100k se ejecuta aparte con `scripts/benchmarks/codebase.py --sizes 10000 100000 --artifacts <carpeta-nueva>`. Requiere las herramientas indicadas en el [README principal](../README.md#compilar-e-instalar-la-memoria).

Para las mediciones de Fase 6, usa el mismo binario y paquete actualizados y carpetas nuevas. `build.ps1 -Test` también compila el contador `examples/memory-token-counts`. El corpus reservado requiere los artefactos externos de [Fase 0](../docs/testing/codebase-intelligence-phase0-0.10.0.md); no copies consultas ni etiquetas al árbol indexado.

Los casos nativos de catálogo y observador necesitan una entrada completa del modelo seleccionado en `models_cache.json` o en el archivo `model_catalog_json` del `CODEX_HOME` que lanza la suite. En un perfil aislado se puede proporcionar esa única entrada JSON y configurar el mismo `model`; el proveedor de las pruebas sigue siendo local y simulado. No se necesitan pesos ni credenciales. El [informe de Fase 6](../docs/testing/codebase-intelligence-0.10.0.md) registra la procedencia de la entrada usada.

```powershell
py -3 -B tests/memory_codebase.py --suite quick --binary target/release/cdx-mem.exe --artifacts target/codebase-quick-01
py -3 -B tests/memory_codebase.py --suite quality --binary target/release/cdx-mem.exe --phase0 C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0 --artifacts target/codebase-quality-01
py -3 -B tests/memory_codebase_hook_latency.py --binary target/release/cdx-mem.exe --samples 20 --artifacts target/codebase-hooks-01
py -3 -B scripts/benchmarks/codebase.py --binary target/release/cdx-mem.exe --sizes 10000 100000 --samples 100 --artifacts target/codebase-scale-01
```

Calidad exige recall@10 medio de al menos 90 % en las 20 positivas, cero pistas automáticas en las cinco negativas y cero rutas prohibidas. El presupuesto se comprueba aparte: hasta 2.000 tokens del resultado MCP completo, incluidos `content.text` y `structuredContent`, y 64 KiB de respuesta. Una respuesta vacía puede cumplir presupuesto y fallar calidad.

La latencia nativa usa Codex CLI 0.174.0 y exige 20 muestras por clase y p95 ≤ 750 ms para inicio, consulta y reinyección tras compactar. Se mide la llamada MCP completa del handler instalado, incluida la admisión del worker cuando hace falta. Se exige una declaración por evento y se rechazan comandos auxiliares añadidos a los eventos medidos. Las trazas de los comandos de compactación se calibran contra sus duraciones nativas. `--samples 1` sirve sólo para diagnóstico.

El arranque de Windows se verifica con `py -3 -B tests/memory_worker_host.py --binary target/release/cdx-mem.exe --artifacts <carpeta-nueva>`, incluido en `build.ps1 -Test`. La prueba comprueba que el hijo predeterminado pertenece al Job de MCP, termina con él y se recupera en una sesión nueva sin duplicar capturas. El caso autónomo explícito conserva el PID y el instante de creación tras el cierre del Job. Ambos verifican parada, entorno, ausencia de ventana y limpieza. El caso ignorado `scheduler_recovers_only_old_same_database_private_orphans_without_running_them` registra tareas propias sin ejecutarlas y comprueba la recuperación. Debe ejecutarse explícitamente al cambiar ese componente.

Cada sesión empieza con un índice listo y el worker en marcha. Se espera el aviso de disponibilidad de `cdx_mem` antes del turno para comprobar las diez herramientas públicas. La espera cuenta en el tiempo desde el arranque de la aplicación hasta el proveedor. Se informan por separado la disponibilidad de MCP y la espera del índice. Los perfiles son desechables y el proveedor es local y simulado. La prueba deja fuera la GUI, la autenticación real y el envío de un turno antes de que MCP esté disponible.

Para comprobar componentes por separado:

```powershell
cargo fmt --check
cargo test --release --locked --all-targets
py -3 -B tests/memory_protocol.py
py -3 -B tests/memory_graph.py
py -3 -B tests/memory_branches.py
py -3 -B tests/memory_codebase.py
py -3 -B tests/memory_codebase_languages.py
py -3 -B tests/memory_codebase_impact.py
py -3 -B tests/memory_codebase_context.py
py -3 -B tests/memory_retrieval_corpus.py --artifacts target/retrieval-check
py -3 -B tests/memory_package.py
```

Compila primero con `build.ps1` para usar un ejecutable y un paquete actualizados. La carpeta indicada por `--artifacts` debe ser nueva. `fixtures/retrieval-corpus.json` se comparte con los tests Rust de recuperación; los otros JSON contienen continuidad y paráfrasis independientes.

Las suites usan bases y perfiles temporales. `memory_e2e.py --live` y `memory_evaluation.py --live` consumen cuota de modelos y se ejecutan aparte. Las pruebas de lifecycle, latencia y diagnósticos de fase 7 dependen de paquetes, ejecutables o inventarios históricos bajo `target/`; sus parámetros permiten seleccionar artefactos cuando la suite los admite.

Las pruebas unitarias Rust usan un inventario de procesos propio de cada hilo, vacío por defecto. Los casos de lifecycle declaran clientes incompatibles, registros válidos, PIDs reutilizados e identidades no verificables; también comprueban que el rechazo conserva los datos y no cambia el esquema. Así la suite puede ejecutarse con Codex abierto.

La CLI y el paquete siguen enumerando los procesos reales del sistema. Las pruebas integradas de actualización y purga conservan el rechazo de clientes antiguos o no atribuibles; ejecútalas sin otras instancias de memoria incompatibles abiertas. El aislamiento de las pruebas unitarias no desactiva esa protección en el ejecutable distribuido.

La [validación de lifecycle y GUI](../docs/testing/lifecycle-and-gui.md) registra los 18 grupos nativos aprobados de la versión 0.8.0, las pruebas manuales de escritorio y la limpieza de las fixtures. Distingue la resolución de skills de la GUI de la ruta literal del hook, comprobada por la suite nativa de contexto.

Memory Branches se comprueba con Git real, MCP vivo, CLI y hooks en proyectos desechables. La suite cubre cambio de rama, ámbito compartido, grafo, cursores, promoción, archivos históricos, olvido, refs empaquetadas, HEAD separado y worktrees. Las pruebas Rust cubren la migración desde schema 4, su rollback y los cambios de rama durante la extracción del observador. No consume cuota de modelos.
