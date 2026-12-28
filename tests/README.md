# Pruebas

Desde la raíz del proyecto, `pwsh -NoProfile -File ./build.ps1 -Test` compila, empaqueta y ejecuta las comprobaciones de formato, Clippy, pruebas Rust y suites de integración. Requiere las herramientas indicadas en el [README principal](../README.md#compilar-e-instalar-la-memoria).

Para comprobar componentes por separado:

```powershell
cargo fmt --check
cargo test --release --locked --all-targets
py -3 -B tests/memory_protocol.py
py -3 -B tests/memory_graph.py
py -3 -B tests/memory_branches.py
py -3 -B tests/memory_retrieval_corpus.py --artifacts target/retrieval-check
py -3 -B tests/memory_package.py
```

Compila primero con `build.ps1` para usar un ejecutable y un paquete actualizados. La carpeta indicada por `--artifacts` debe ser nueva. `fixtures/retrieval-corpus.json` se comparte con los tests Rust de recuperación; los otros JSON contienen continuidad y paráfrasis independientes.

Las suites usan bases y perfiles temporales. `memory_e2e.py --live` y `memory_evaluation.py --live` consumen cuota de modelos y se ejecutan aparte. Las pruebas de lifecycle, latencia y diagnósticos de fase 7 dependen de paquetes, ejecutables o inventarios históricos bajo `target/`; sus parámetros permiten seleccionar artefactos cuando la suite los admite.

Las pruebas unitarias Rust usan un inventario de procesos propio de cada hilo, vacío por defecto. Los casos de lifecycle declaran clientes incompatibles, registros válidos, PIDs reutilizados e identidades no verificables; también comprueban que el rechazo conserva los datos y no cambia el esquema. Así la suite puede ejecutarse con Codex abierto.

La CLI y el paquete siguen enumerando los procesos reales del sistema. Las pruebas integradas de actualización y purga conservan el rechazo de clientes antiguos o no atribuibles; ejecútalas sin otras instancias de memoria incompatibles abiertas. El aislamiento de las pruebas unitarias no desactiva esa protección en el ejecutable distribuido.

La [validación de lifecycle y GUI](../docs/testing/lifecycle-and-gui.md) registra los 18 grupos nativos aprobados de la versión 0.8.0, las pruebas manuales de escritorio y la limpieza de las fixtures. Distingue la resolución de skills de la GUI de la ruta literal del hook, comprobada por la suite nativa de contexto.

Memory Branches se comprueba con Git real, MCP vivo, CLI y hooks en proyectos desechables. La suite cubre cambio de rama, ámbito compartido, grafo, cursores, promoción, archivos históricos, olvido, refs empaquetadas, HEAD separado y worktrees. Las pruebas Rust cubren la migración desde schema 4, su rollback y los cambios de rama durante la extracción del observador. No consume cuota de modelos.
