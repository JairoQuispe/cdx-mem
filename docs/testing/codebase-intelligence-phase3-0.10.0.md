# Evidencia de Fase 3 de Codebase Intelligence

La Fase 3 añade selección de contexto por tarea y la herramienta MCP de lectura `memory_code`. CLI y MCP comparten `CodeRequest` y `CodebaseStore::query`; devuelven rutas distintas, símbolos, rangos, razones y referencias a recuerdos vigentes. El [contrato](../reference/codebase-contract.md) documenta la selección conservadora y sus límites.

Los artefactos se conservan en [phase3-0.10.0](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0), fuera del repositorio. Los candidatos intermedios se distinguen de la validación final por sus nombres de log y SHA.

## Resultados de verificación

| Comprobación | Resultado |
|---|---|
| Formato y Clippy | `cargo fmt --all -- --check` y `cargo clippy --release --locked --all-targets -- -D warnings` aprobados. |
| Rust | 233 pruebas y una del auxiliar de tokens aprobadas con dos hilos de suite; cero fallos y cero omitidas. Incluye siete pruebas del motor de contexto. |
| Paquete Windows | `build.ps1` aprobado con binario y relay vinculados por SHA. |
| Aceptación CLI/MCP | 36 grupos aprobados; [context-2/result.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/context-2/result.json). |
| Acceso progresivo en Codex | 22 grupos de protocolo y 21 comprobaciones en siete conversaciones nuevas con proveedor local simulado; [progressive-1/result.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/progressive-1/result.json). |
| Aislamiento nativo | [isolation-1/result.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/isolation-1/result.json) aprobado: cero inferencias reales, configuración sintética conservada y sin lectura/copia de autenticación o modificación del perfil real. |
| Coste de esquemas y Code Mode | [schema-cost-3/result.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/schema-cost-3/result.json) aprobado: 24 representaciones medidas, diez bindings públicos invocables, roundtrip MCP real y rechazo de ambos receptores internos en modo directo y Code Mode. |
| Regresión de código | Fase 1: 15 grupos; Fase 2: 33 grupos, aprobados sobre el mismo candidato. |
| Regresión de memoria | Protocolo MCP: 13 grupos; grafo: 12; ramas: 15, todos aprobados. |

El candidato empaquetado tiene SHA-256 `d999d6af06b05d286300d4c2316c8e3562cda35164658eed021e7ec2c0971e7d`, versión 0.10.0, memoria 6, contexto 2 y worker 2. Los logs `fmt-3.log`, `clippy-3.log`, `cargo-tests-3.log` y `build-3.log` corresponden a ese código; [source-3.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/source-3.json) conserva 38 hashes de fuentes y pruebas.

[source-final.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/source-final.json) actualiza únicamente el hash del adaptador de prueba de coste de esquemas, repetido después en `schema-cost-3`. El runtime, los demás tests y el paquete conservan sus hashes anteriores.

La [auditoría final](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/audit-final.json) contrasta fuentes, ejecutable, paquete y suites mediante SHA, comprueba los siete hilos distintos y los cuatro checks de Fase 3. El grafo conserva su [resultado completo](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/graph-result-final.json).

Las medidas `o200k_base` describen estas serializaciones observadas, no facturación ni ahorro:

| Representación | Bytes UTF-8 | Tokens de texto |
|---|---:|---:|
| Catálogo nativo de diez herramientas públicas | 8.716 | 2.182 |
| Componente de memoria de la petición directa | 8.058 | 1.797 |
| Componente de memoria de la petición Code Mode | 11.371 | 2.763 |

Las representaciones tienen envolturas distintas; no se suman ni se interpretan como coste facturado. El JSON completo conserva los controles sin MCP, MCP vacío, plugin directo y Code Mode.

## Requisitos y evidencia

| Checklist de Fase 3 | Implementación y comprobación |
|---|---|
| Contexto por tarea | [codebase_context.rs](../../src/memory/codebase_context.rs) publica FTS5 con nombres, nombres cualificados y rutas, separando camel/snake. Prioriza exactos, filtra evidencia léxica débil, incorpora archivos de memoria y expande por referencias directas resueltas. Deduplica por ruta: diez por defecto, máximo quince. Cada resultado explica su motivo. |
| Memoria vigente y desempate | [retrieval.rs](../../src/memory/retrieval.rs) selecciona decisiones o soluciones con archivos antes de limitar candidatos, usando la vista de recuerdos activos de rama o compartidos. El motor contrasta rutas con snapshot y política, incluye ID/revisión y cuenta IDs distintos para desempatar. Consulta estas asociaciones al vuelo: corrección y olvido no requieren reindexar código. |
| MCP y CLI compartidos | [codebase.rs](../../src/memory/codebase.rs), [main.rs](../../src/main.rs) y [mcp.rs](../../src/mcp.rs). Acciones `context`, `impact`, `status`; argumentos incompatibles o desconocidos, límites inválidos y rutas externas se rechazan. Scope desde el host en cada llamada y ticket del cliente conservado al abrir la conexión de código. |
| Catálogo, instrucciones y aislamiento | Diez herramientas públicas y dos receptores internos. Metadatos de solo lectura para `memory_code`; [skill](../../plugins/cdx-mem/skills/memory-manage/SKILL.md) y [esquema](../reference/contracts.schema.json) actualizados. [events.rs](../../src/memory/events.rs) excluye nombres propios y cualificados para evitar feedback. Se revisan acceso progresivo, coste de esquemas y aislamiento nativo. |

## Cierre verificable

La [aceptación CLI/MCP](../../tests/memory_codebase_context.py) usa bases, perfiles y proyectos Git desechables. Compara rutas ordenadas, clases, rangos y referencias sobre el mismo snapshot. La consulta española es «¿Dónde se priorizan los pendientes al abrir un chat?». Sin asociación suficiente se abstiene; una decisión explícita con `files` permite seleccionar el archivo y explicar el vínculo.

La suite corrige la decisión para mover su asociación, olvida la nueva versión y verifica la retirada de IDs y rutas anteriores. Prueba decisiones y soluciones, excluye findings, archivos inexistentes y otro proyecto; comprueba el desempate por varios recuerdos sin superar una coincidencia exacta. Un cliente MCP permanece abierto durante los cambios de rama: el índice incompatible devuelve `stale`, y tras reindexar solo usa recuerdos de la rama visible y compartidos. Una pregunta ajena devuelve resultados vacíos.

El [ensayo sobre una copia limpia de cdx-mem](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/real-repository/result.json) repite la consulta española del plan: sin checkpoint devuelve cero rutas; una decisión explícita que vincula `retrieval.rs` y `context.rs` sitúa esos dos archivos primero. CLI y MCP devuelven las mismas diez rutas ordenadas, incluidas referencias directas. La base y el perfil son desechables y no modifican recuerdos reales.

[memory_progressive.py](../../tests/memory_progressive.py) verifica además conversaciones Codex nuevas con un proveedor HTTP local simulado: lector sin checkpoint, escritor explícito y nuevo lector con la misma consulta española. La herramienta llega al proveedor con el catálogo del paquete instalado en un perfil aislado. El resultado contiene el ID y revisión vigentes, rangos válidos y procedencia del escritor; la CLI entrega las mismas rutas sin reindexar después de guardar.

## Persistencia, privacidad y compatibilidad

El esquema global sigue en 6. El caché FTS tiene versión propia 1 y se publica atómicamente junto al snapshot y al grafo. Un trigger de eliminación del estado limpia el proyecto una vez, también cuando un binario anterior reemplaza el snapshot. Las consultas no crean tablas y los cachés ausentes o incompatibles piden reindexar. La purga conserva otros proyectos e invalida los tickets anteriores incluso después de rehabilitar.

El motor verifica vigencia, ámbito, identidad y rutas. No existe un campo `verified` en el modelo: no se certifica la verdad de un recuerdo ni se interpreta `source.evidence` como certificación. Las respuestas de código no copian cuerpos o citas y no persisten sugerencias como hechos. Los resultados siguen siendo evidencia no confiable.

La elegibilidad precede al corte de cinco recuerdos: decisiones con rutas excluidas o inexistentes no desplazan a una candidata válida dentro del presupuesto de recuperación. Un recuerdo que mezcle una ruta sensible con otra pública se descarta completo. La tokenización incluye el límite entre dígitos y mayúsculas, como `DecodeV2Packet`.

Las consultas mantienen las comprobaciones de exclusiones, rutas regulares, rama, commit, política y ciclo de vida. Devuelven `analyzed_files=0`; la lectura del cuerpo queda a las herramientas de archivos del agente. La captura excluye `memory_code` y variantes cualificadas.

## Delegación y revisión

Tres subagentes Codex implementaron motor FTS, superficie MCP/CLI y aceptación nativa. El hilo principal integró memoria vigente, tickets, publicación/purga, documentación y verificaciones. Context Mode se usó para indexar y consultar fuentes y resumir logs. El corpus reservado de Fase 0 no se abrió ni se utilizó para ajustar ranking.

El [registro de Context Mode y delegación](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/context-mode.json) identifica herramientas, fuentes y tareas. El [recibo público de revisión final](C:/PROGRAMACION/codebase-intelligence-evidence/phase3-0.10.0/review-final.json) confirma los cuatro requisitos sin discrepancias y mantiene explícito el límite de limpieza de descendientes.

Se reutilizó y supervisó el hilo del proyecto `01a2bd1a-7cbd-7ec3-82c3-8efabc619a69` para criterios, revisión estática y auditoría de artefactos. La primera suite descubrió que Serde ignoraba campos adicionales en la variante unitaria `status`; se cambió a una variante de estructura vacía con rechazo estricto, conservando el contrato JSON.

La revisión también encontró el corte prematuro de recuerdos antes de validar sus rutas y la separación incompleta de identificadores con dígitos; ambas correcciones tienen regresiones. La aceptación detectó la preferencia léxica por una declaración de módulo frente al archivo de implementación, corregida sin alterar la prioridad de nombres exactos. La adaptación de discovery de Code Mode en la suite de coste conserva los nombres publicados y valida el binding real, sin asumir un prefijo o sintaxis de identificador.

El segundo intento de coste conservó evidencia del recorte de 1.079 tokens al imprimir descripciones completas en el probe de discovery. Se compactó ese probe a nombre y binding, manteniendo diez públicos, ningún interno, roundtrip real y denegaciones app-only. Las métricas de catálogos completos y peticiones iniciales permanecen intactas; el probe compacto no mide las descripciones diferidas. Los intentos fallidos se retienen y no se presentan como validación final.

## Reproducción

Usar carpetas nuevas para los artefactos y perfiles desechables. Los proveedores de las suites son locales y simulados: no hay inferencias ni consumo de cuota de modelos reales.

```powershell
cargo fmt --all -- --check
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked --all-targets -- --test-threads=2
cargo build --release --locked --example memory-token-counts
pwsh -NoProfile -File ./build.ps1
py -3 -B tests/memory_codebase_context.py --artifacts C:/ruta/phase3-context
py -3 -B tests/memory_progressive.py --artifacts C:/ruta/phase3-progressive
py -3 -B tests/memory_evaluation_isolation.py --artifacts C:/ruta/phase3-isolation
py -3 -B tests/memory_schema_cost.py --artifacts C:/ruta/phase3-schema-cost
```

`build.ps1 -Test` incluye las tres suites de código. Esta validación ejecuta los componentes por separado para conservar sus logs. El conjunto Rust usa dos hilos de suite; la prueba de apertura concurrente mantiene sus seis hilos internos.

## Límites

La indexación sigue siendo manual; cambiar el código sin commit requiere `code index`. La búsqueda es léxica y conservadora, con asociaciones explícitas de memoria, sin embeddings ni inferencia de tipos. No se validan aún las metas de recall, 100.000 archivos ni p95 de Fase 6. Los conteos de esquemas describen las representaciones observadas, no facturación ni ahorro de proveedor.

El smoke de aislamiento acredita sus tres probes de configuración, catálogo y transporte. Registra los exec terminados y el worker detenido sin lock, pero mantiene `process_tree_cleanup_verified=false`: no incluye el acta independiente de PID, nacimiento, imagen y ascendencia para todos los descendientes. No se presenta como certificado para `memory_evaluation.py --live`, cuyo gate exige esa comprobación adicional.

No se instala el candidato en el perfil real ni se abre una base de memoria del usuario. Las pruebas de conversaciones usan instalaciones aisladas. La actualización incremental y la cola de indexación corresponden a Fase 4.
