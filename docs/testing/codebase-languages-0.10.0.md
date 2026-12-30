# Indexación estructural de Odoo y aplicaciones de escritorio

El candidato local mantiene la versión de paquete `0.10.0`. Su ejecutable Windows tiene SHA256 `b89a1a2f1b197ca30a8d69e927fa5d276bdd3414b20d8a8a5d41cbd23ca07c70`. El ejecutable y el relay empaquetados se contrastaron con `plugins/cdx-mem/bin/runtime.json`; la skill distribuible incluye los lenguajes y filtros nuevos.

## Alcance comprobado

Python y XML de Odoo/QWeb, TypeScript/TSX, JavaScript/JSX, variantes de módulos, HTML y CSS se analizan sin ejecutar el proyecto. Las pruebas comprueban declaraciones y rangos, modelos y campos Odoo, XML IDs, herencia de vistas, imports estáticos, exports por defecto, scripts inline, selectores y estilos enlazados. El ejemplo de escritorio incluye también una entrada `electron/main.cts` fuera de `src`.

La configuración de Odoo admite exactamente cinco archivos Python/XML de `custom_addons` en la fixture. Excluye `odoo-src`, JavaScript del addon y rutas sensibles. Se comprueban precedencia de exclusiones, tipos/globs inválidos, invalidación inmediata de una vista anterior e independencia entre proyectos del mismo MCP. Los nuevos filtros no cambian `capture`.

Las consultas no vuelven a analizar código. Las ediciones Python/CSS analizan un archivo; los archivos intactos reutilizan hechos. Una caché de hechos versión 1 se vuelve a analizar; la versión nueva es 2 y el grafo pasa a 3, sin cambiar el esquema global 6. Los cuerpos, literales por defecto y contenido arbitrario de HTML/JSON no aparecen en hechos persistidos.

## Verificación en Windows

| Comando | Resultado |
|---|---|
| `cargo fmt --check` | Correcto. |
| `cargo clippy --locked --all-targets -- -D warnings` | Correcto, sin advertencias. |
| `cargo test --locked --all-targets -- --test-threads=1 --quiet` | 337 pruebas del ejecutable y una del ejemplo correctas; seis pruebas manuales omitidas. |
| `pwsh -NoProfile -File build.ps1` | Compilación release y empaquetado correctos. |
| `py -3 -B tests/memory_codebase_languages.py --artifacts target/codebase-languages-final/languages` | 13 comprobaciones, 16 consultas de contexto con paridad CLI/MCP y siete comprobaciones de impacto. |
| `py -3 -B tests/memory_codebase_impact.py --artifacts target/codebase-languages-final/impact` | 33 comprobaciones correctas de resolución Rust, límites, aislamiento y repositorio real. |
| `py -3 -B tests/memory_codebase_context.py --artifacts target/codebase-languages-final/context` | 36 comprobaciones correctas, incluidos 21 rechazos de solicitudes MCP inválidas. |
| `py -3 -B tests/memory_codebase.py --suite quick --artifacts target/codebase-languages-final/quick` | 15 comprobaciones CLI y cinco comprobaciones de MCP, hooks, compactación e incrementalidad correctas. |
| `git diff --check` | Correcto. |

Los informes JSON están bajo `target/codebase-languages-final/`. Las cuatro suites de integración registran el SHA256 anterior y cero llamadas a modelos. Los esquemas de configuración conservan definiciones idénticas de `CodebasePolicy`; las configuraciones de ejemplo se usan directamente en la prueba de lenguajes.

La aceptación de impacto comprobaba una prueba concreta dentro de una lista de proximidad ya truncada por otros archivos. El runtime anterior y el nuevo devolvían los mismos veinte elementos, sin esa prueba. Se conserva la comprobación del llamador real y se consulta su archivo por separado para comprobar proximidad, sin modificar el ranking del producto.

## Límites de esta evidencia

No acredita una instalación o una sesión visual en el otro host, la ejecución de Odoo 20 ni la ejecución de una aplicación Electron/Tauri. Tampoco repite los ensayos de escala 10k/100k o la evaluación histórica de recuperación. Los resultados del candidato base no se atribuyen a estos lenguajes nuevos.

Los destinos dinámicos, el registro Odoo en ejecución y los alias de bundler no se infieren. El [contrato](../reference/codebase-contract.md#lenguajes-y-relaciones-estáticas) describe los límites y presupuestos. Para usar el paquete en otro host hay que actualizarlo y abrir conexiones nuevas; no se cambió la instalación activa durante estas pruebas.
