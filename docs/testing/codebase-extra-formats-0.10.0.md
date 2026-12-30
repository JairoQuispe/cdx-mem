# JSON, PowerShell, Markdown, Java y proyectos C#

El paquete local `0.10.0` incorpora estos formatos con el ejecutable Windows SHA256 `29d0a9ca492a5b93a7722b2b0834d4112bba856bd9f3b20645d3120deeba4439`. El ejecutable de release, el payload del paquete y el bootstrap Node tienen huellas coincidentes.

## Cobertura

- `.json`: claves, tipos, objetos, arrays, rutas JSON Pointer y rangos de líneas. Las consultas mantienen los fragmentos como datos y validan por separado la ruta del archivo. No guarda valores ni sigue `$ref`.
- `.ps1`, `.psm1`, `.psd1`: funciones, clases, métodos, propiedades, parámetros, enums y claves de manifiestos/hashtables, sin ejecutar PowerShell ni importar módulos.
- `.md`: encabezados ATX/Setext, jerarquía y rangos de secciones y etiquetas de enlaces. La prosa, destinos de enlaces y bloques de código no se guardan como símbolos.
- `.java`, `.cs`: declaraciones de tipos, métodos, constructores, campos, propiedades e imports/paquetes/namespaces, según el lenguaje. No se resuelven dependencias mediante Java o .NET.
- `.csproj`, `.props`, `.targets`, `.slnx`: elementos, grupos y propiedades de MSBuild, paquetes y referencias declaradas; no evalúa proyectos ni abre los destinos de las referencias.

El [ejemplo de escritorio](../reference/codebase.desktop.config.example.json) incluye estas extensiones en todas las carpetas admitidas del proyecto. El [ejemplo de Odoo](../reference/codebase.odoo.config.example.json) conserva exclusivamente Python/XML de `custom_addons`. Se mantienen exclusiones, `.gitignore`, aislamiento y protección de rutas sensibles.

La caché de hechos pasa a versión 3; la siguiente reconciliación vuelve a analizar las entradas incompatibles, incluidos JSON que antes solo tenían ruta. El esquema global de memoria sigue en 6 y el grafo en 3.

## Pruebas

| Comprobación | Resultado |
|---|---|
| `cargo fmt --check` y `git diff --check` | Correctos. |
| `cargo clippy --locked --all-targets -- -D warnings` | Correcto. |
| `cargo test --locked --all-targets -- --test-threads=2 --quiet` | 343 pruebas del ejecutable y una del ejemplo correctas; seis pruebas manuales omitidas. |
| `pwsh -NoProfile -File build.ps1` | Release y paquete generados; huellas verificadas. |
| `tests/memory_codebase_languages.py` | 15 comprobaciones y 29 consultas con paridad CLI/MCP: formatos nuevos, rangos, filtros, privacidad, edición JSON y actualización de cachés anteriores. |
| `tests/memory_codebase_context.py` | 36 comprobaciones correctas de contexto y aislamiento. |
| `tests/memory_codebase_impact.py` | 33 comprobaciones correctas de compatibilidad Rust e impacto. |
| `tests/memory_codebase.py --suite quick` | 15 comprobaciones CLI y cinco de MCP, hooks, compactación e incrementalidad correctas. |
| `tests/memory_codebase_incremental.py --self-check` | Autocomprobaciones del monitor y de las fixtures correctas. |
| `tests/memory_codebase_incremental.py --sizes 64` | Correcto: 26 comprobaciones del árbol mixto, worker, cambios incrementales y recuperación, más los controles auxiliares. |

Los informes JSON del binario final están bajo `target/codebase-extra-formats-verified/`. Las cuatro suites de contexto/impacto/lenguajes/quick registran el mismo SHA256 y cero llamadas a modelos. Las pruebas de migración simulan hechos JSON vacíos de versión 2 y comprueban su reconstrucción con claves consultables.

Los contadores de análisis se ajustaron al soporte nuevo: el smoke inicial analiza tres Rust y su política JSON; los ensayos mixtos cuentan los Rust, JSON y Markdown del inventario. En la fixture de 64 archivos se analizan 63; `Cargo.toml` conserva solo su ruta. No se modificaron los umbrales de latencia ni los presupuestos del worker. El resultado `goal_scale_gate_passed:false` es esperado: 64 archivos verifican funcionamiento y no equivalen al ensayo 10k/100k.

## Límites

Los parsers aceptan fuentes UTF-8 dentro de los límites del [contrato](../reference/codebase-contract.md#lenguajes-y-relaciones-estáticas). JSON es estricto; JSONC/JSON5 y las soluciones clásicas `.sln` no tienen parser. La extracción no acredita compilación de Java/C#, importación de módulos PowerShell ni una instalación en otro host. No repite la cualificación de escala de 10k/100k archivos ni la evaluación histórica de recuperación.
