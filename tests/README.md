# Pruebas

Desde la raíz del proyecto, `pwsh -NoProfile -File ./build.ps1 -Test` compila, empaqueta y ejecuta las comprobaciones de formato, Clippy, pruebas Rust y suites de integración. Requiere las herramientas indicadas en el [README principal](../README.md#compilar-e-instalar-la-memoria).

Para comprobar componentes por separado:

```powershell
cargo fmt --check
cargo test --release --locked --all-targets
py -3 -B tests/memory_protocol.py
py -3 -B tests/memory_graph.py
py -3 -B tests/memory_retrieval_corpus.py --artifacts target/retrieval-check
py -3 -B tests/memory_package.py
```

Compila primero con `build.ps1` para usar un ejecutable y un paquete actualizados. La carpeta indicada por `--artifacts` debe ser nueva. `fixtures/retrieval-corpus.json` se comparte con los tests Rust de recuperación; los otros JSON contienen continuidad y paráfrasis independientes.

Las suites usan bases y perfiles temporales. `memory_e2e.py --live` y `memory_evaluation.py --live` consumen cuota de modelos y se ejecutan aparte. Las pruebas de lifecycle, latencia y diagnósticos de fase 7 dependen de paquetes, ejecutables o inventarios históricos bajo `target/`; sus parámetros permiten seleccionar artefactos cuando la suite los admite.

La validación inicial de la reorganización encontró 174 pruebas Rust correctas y diez fallidas al detectar clientes antiguos sin verificar. Esos fallos ya estaban presentes antes de mover archivos; las protecciones de migración y purga requieren cerrar esos clientes para completar la suite en ese entorno.
