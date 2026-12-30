# Codebase Intelligence para cdx-mem 0.10.0

**Plan de implementación · Rust primero · Base 0.9.0 en `fe1148b`**

Al pedir un cambio en un repositorio grande, Codex debe recibir una lista corta de archivos, símbolos y pruebas con el motivo de cada sugerencia. Al seleccionar una función, debe poder ver quién la llama y qué decisiones anteriores afectan al cambio. Todo debe funcionar localmente, incluso en un proyecto sin recuerdos.

## Orden de entrega

| Fase | Resultado demostrable | Depende de | Jornadas estimadas |
|---|---|---|---:|
| 0 | Casos de aceptación y referencia 0.9.0 congelados | — | 0,5 |
| 1 | Localizar una función Rust por CLI después de reiniciar | 0 | 1,5–2,5 |
| 2 | Ver llamadas, dependencias y pruebas con evidencia | 1 | 1–2 |
| 3 | Pedir contexto desde Codex y recuperar decisiones anteriores | 1 y 2 | 1–2 |
| 4 | Mantener el índice al editar o cambiar de rama, en segundo plano | 1 y contrato de referencias de 2 | 2–3 |
| 5 | Recibir pistas automáticamente dentro del presupuesto actual | 3 y 4 | 1–1,5 |
| 6 | Validar escala, actualización y paquete de Windows | 5 | 1–1,5 |

**Previsión de 8–13 jornadas de una persona** con el entorno de compilación disponible. Primera demostración en 2–3 jornadas. Revisar la estimación al medir por primera vez el análisis y la escritura en SQLite. Si hay dos frentes, separar consultas (2 y 3) de actualización (4) tras acordar cómo se guardan referencias en la fase 1.

**Primer día.** Reservar el paquete anterior, fijar los tres casos de desarrollo y escribir una prueba que indexe un archivo Rust temporal, cierre la conexión y vuelva a buscar una función. Implementar lo justo para pasarla. Ampliar después al repositorio completo. Cada fase debe dejar una demostración repetible y sus pruebas en el mismo cambio.

**Alcance de 0.10.0.** Repositorios Git en Windows. Analizar estructura y llamadas de Rust. En proyectos mixtos, incluir rutas, nombres, pruebas, configuración y documentación relacionadas por nombre o memoria. Mantener la memoria actual en directorios sin Git. Dejar para después otros analizadores, expansión de macros, resolución completa de tipos, embeddings, interfaz gráfica y sincronización remota.

## Fase 0 · Fijar las pruebas antes de ajustar el buscador

**Objetivo.** Saber qué debe encontrar el producto y poder comparar la actualización con un paquete anterior.

- [x] Conservar el paquete 0.9.0, su ejecutable y SHA fuera de las salidas que regenera [build.ps1](../build.ps1). Usar bases y perfiles desechables. Registrar el commit, máquina y condiciones de referencia.
- [x] Usar los tres casos siguientes para desarrollo. Ejecutar las búsquedas literales de referencia por ruta e identificador y guardar los resultados antes de ajustar pesos.
- [x] **En paralelo, antes de la fase 3**, completar un conjunto independiente de 20 tareas positivas y 5 negativas sobre código Rust real, con consultas en español e inglés, rutas imprescindibles, rutas prohibidas y motivos. Separar tareas con identificador exacto de preguntas en lenguaje natural. Fijar el commit y el hash de las etiquetas fuera del árbol indexado. Para cambios históricos, usar el árbol anterior al cambio y excluir recuerdos posteriores.
- [x] **En paralelo, antes de la fase 4**, preparar un generador reproducible de repositorios de 10.000 y 100.000 archivos. Variar tamaños, profundidad, módulos, homónimos y cantidad de referencias. Registrar cuántos archivos son Rust y cuántos se analizaron realmente.

| Caso de desarrollo en cdx-mem | Resultado que debe demostrar |
|---|---|
| «¿Dónde cambio la prioridad de los pendientes al abrir un chat?» | Localizar [latest_pending](../src/memory/retrieval.rs) y su uso en [context.rs](../src/memory/context.rs). Distinguir inicio, reanudación y compactación. |
| «¿Qué pasa si modifico cómo se filtran los archivos sensibles?» | Partir de [sensitive_target](../src/memory/events.rs), mostrar consumidores comprobables y la prueba de exclusión de contexto. |
| «¿Qué tablas limpia la purga del proyecto?» | Localizar [purge_project](../src/memory/lifecycle.rs), el borrado del [grafo](../src/memory/graph.rs) y la prueba de aislamiento de [graph_tests.rs](../src/memory/graph_tests.rs). |

**Cierre.** Repetir los tres casos desde una copia limpia y conservar el paquete de referencia. Las dos tareas paralelas pueden seguir durante las fases 1 y 2. Este repositorio tiene 26 archivos Rust versionados en el commit base y sirve para depurar los recorridos. La prueba de escala requiere otro volumen.

**Completada el 28 de diciembre de 2026.** El [informe de Fase 0](testing/codebase-intelligence-phase0-0.10.0.md) documenta paquete, búsquedas repetidas, corpus reservado y ambos árboles verificados. Los datos están fuera del repositorio y el código del producto sigue en 0.9.0. El informe explica el alcance de la reserva del corpus y la retención de argumentos de Context Mode que no se auditó.

## Fase 1 · Entregar una búsqueda persistente por CLI

**Objetivo.** Encontrar `latest_pending` con su archivo y línea sin volver a analizar el repositorio en cada consulta.

- [x] Añadir `code index`, `code status` y `code context CONSULTA` en [main.rs](../src/main.rs). Concentrar el motor en `src/memory/codebase.rs` y registrarlo en [mod.rs](../src/memory/mod.rs). Empezar con indexación manual y búsqueda exacta. Reutilizar el mismo motor en las fases siguientes.
- [x] Migrar SQLite de 5 a 6 en [store.rs](../src/memory/store.rs). Aceptar explícitamente la versión 5. Ejecutar la migración de ramas solo cuando la versión original sea menor que 5 y la de código cuando sea menor que 6. Mantener el bloqueo y la transacción existentes. Probar base nueva, 4 → 6, 5 → 6 y fallo a mitad de migración. Adaptar la expectativa de [branch_store.rs](../src/memory/branch_store.rs).
- [x] Crear tablas de estado por proyecto, archivos, símbolos y referencias. Guardar generación del índice, rama y generación de rama, commit cuando exista, huella de la política, ruta relativa, huella BLAKE3 del archivo, nombre cualificado, clase de símbolo y líneas. Rechazar desde la primera consulta un índice de otra rama, proyecto o política. Indexar búsqueda por nombre, ruta y ambos sentidos de las referencias. Mantener el índice de código separado de [graph.rs](../src/memory/graph.rs), cuyas entidades dependen de recuerdos activos.
- [x] Enumerar con `git ls-files -z --cached --others --exclude-standard` desde la raíz verificada por [Scope](../src/memory/scope.rs). Deduplicar y excluir archivos borrados, binarios, artefactos generados, secretos, rutas excluidas, submódulos y enlaces que puedan salir del proyecto. Validar la ruta antes de abrir. Aplicar [la política de captura](../src/memory/capture_runtime.rs) y [el filtro existente](../src/memory/events.rs) al indexar y antes de devolver resultados.
- [x] Para Rust usar `syn` con `full` y `visit`, y `proc-macro2` con `span-locations`. Ambos figuran en [Cargo.lock](../Cargo.lock) como dependencias transitivas. Declarar su uso directo y comprobar el build de Windows. Extraer módulos, funciones, métodos, tipos, traits, imports y pruebas. Guardar firmas compactas sin cuerpos ni literales sensibles. Un archivo incompleto conserva solo la ruta y un diagnóstico acotado.
- [x] Incluir el índice, sus búsquedas y trabajos en [purge_project](../src/memory/lifecycle.rs). Reutilizar las comprobaciones de generación y cliente. Comprobar que purgar A conserva B y que un trabajo antiguo no repuebla A.

**Cierre.** En una copia desechable, indexar, cerrar el proceso y consultar `latest_pending`. La primera ruta debe ser `src/memory/retrieval.rs`, con un rango que contenga la definición. Tras reiniciar, la consulta debe analizar **cero archivos**. Los datos y relaciones de 0.9.0 deben conservarse.

**Completada el 28 de diciembre de 2026.** El [informe de Fase 1](testing/codebase-intelligence-phase1-0.10.0.md) recoge el build Windows, la aceptación CLI, las pruebas de migración y purga, la fixture creada por 0.9.0 y las verificaciones de privacidad. Documenta el paralelismo utilizado, el rechazo nativo ante clientes antiguos activos y los límites de esta entrega manual.

## Fase 2 · Mostrar el impacto de cambiar una función

**Objetivo.** Responder quién usa un símbolo, en qué líneas y qué pruebas conviene revisar.

- [x] Construir el mapa de módulos por crate. Cubrir `mod`, `#[path]`, `use`, alias y rutas `crate`, `self` y `super`. El propio [store.rs](../src/memory/store.rs) carga tres módulos con `#[path]`. Extraer las llamadas y conservar el lugar de origen, incluso si el destino aún es incierto.
- [x] Resolver referencias directas cuando exista un destino inequívoco. Separar importaciones, llamadas y coincidencias por nombre. Ante métodos sin tipo conocido, macros o varios destinos posibles, exponer la ambigüedad. Una prueba vecina se recomienda por proximidad, sin afirmar que cubre la función.
- [x] Añadir `code impact ARCHIVO --symbol NOMBRE`. Consultar referencias inversas, empezando por las directas y ampliando hasta dos saltos. Deduplicar ciclos y acotar entradas examinadas, resultados y tamaño de salida. Incluir el camino y `truncated` si se alcanzó un límite.

**Cierre.** Consultar `latest_pending` en `src/memory/retrieval.rs` debe señalar su llamada desde `src/memory/context.rs` y sugerir la prueba `startup_reserves_one_title_for_the_latest_visible_pending`. Una prueba con dos funciones homónimas, alias y un ciclo debe impedir atribuciones arbitrarias y recorridos infinitos.

**Completada el 28 de diciembre de 2026.** El [informe de Fase 2](testing/codebase-intelligence-phase2-0.10.0.md) registra el cierre real, 33 grupos nativos, 224 pruebas Rust y las regresiones de memoria. Incluye el contrato conservador de resolución, compatibilidad con índices de Fase 1, límites, delegación con Context Mode y revisión supervisada en el hilo del proyecto. La instalación activa permanece sin cambios.

## Fase 3 · Seleccionar contexto por tarea y conectarlo con la memoria

**Objetivo.** Usar la función desde una conversación nueva de Codex, incluso cuando el usuario desconoce los nombres internos.

- [x] Ampliar `code context` con FTS5 sobre nombres y rutas. Separar identificadores en palabras. Recuperar candidatos por coincidencia exacta, términos de la tarea y archivos de recuerdos relevantes. Expandir después por referencias directas. Dar prioridad a coincidencias exactas y explicar cada resultado. Devolver hasta 10 rutas por defecto, con límite de 15 y sin rellenar huecos con coincidencias débiles.
- [x] Aprovechar [retrieval.rs](../src/memory/retrieval.rs) y recuerdos visibles de la rama o compartidos. Usar `files` de decisiones y soluciones vigentes como vínculo entre el vocabulario del usuario y el código. Si varios recuerdos verificados asocian los mismos archivos, usar esa coincidencia para desempatar. Calcularla al consultar para que corregir u olvidar retire la señal. No convertir sugerencias del propio motor en hechos.
- [x] Añadir una única herramienta de lectura `memory_code` en [mcp.rs](../src/mcp.rs) con acciones `context`, `impact` y `status`. Compartir validación y consultas con la CLI. Tomar el proyecto del host. Rechazar rutas externas, límites inválidos y combinaciones ambiguas. Devolver estado, ruta, símbolo, líneas, motivo, referencias a recuerdos y truncamiento. Para leer el cuerpo, Codex abre el archivo en el rango sugerido.
- [x] Actualizar catálogo, instrucciones, despacho y prueba de recuento en Rust. Pasar de 9 a 10 herramientas públicas y conservar los dos receptores internos. Revisar [acceso progresivo](../tests/memory_progressive.py), [aislamiento](../tests/memory_evaluation_isolation.py), [coste de esquemas](../tests/memory_schema_cost.py) y la exclusión de herramientas propias en [events.rs](../src/memory/events.rs).

**Cierre.** CLI y MCP devuelven las mismas rutas ordenadas. Repetir la consulta en español con y sin un checkpoint que vincule la decisión a los archivos. Tras corregir, olvidar o cambiar de rama, la explicación debe perder la asociación anterior. Ante una pregunta ajena al proyecto, abstenerse.

**Completada.** El [informe de Fase 3](testing/codebase-intelligence-phase3-0.10.0.md) documenta 233 pruebas Rust y una del auxiliar, 36 grupos CLI/MCP, siete conversaciones Codex nuevas con proveedor local simulado, aislamiento y coste de esquemas. Incluye la consulta española sobre una copia limpia de cdx-mem, retirada de asociaciones, diez herramientas públicas, delegación con Context Mode y revisión supervisada. El índice sigue siendo manual y el smoke de aislamiento no sustituye la certificación adicional de limpieza de descendientes para una evaluación live.

### Demostración propuesta al terminar la fase 3

Estos comandos y esta llamada MCP forman el contrato previsto para 0.10.0. Ejecutarlos en un perfil temporal.

```powershell
cdx-mem --project . code index
cdx-mem --project . code status
cdx-mem --project . code context "¿Dónde se priorizan los pendientes al abrir un chat?"
cdx-mem --project . code impact src/memory/retrieval.rs --symbol latest_pending
```

```json
{"action":"impact","file":"src/memory/retrieval.rs","symbol":"latest_pending"}
```

## Fase 4 · Actualizar solo lo que cambia

**Objetivo.** Editar tres archivos en un repositorio de 100.000 sin analizar otra vez los otros 99.997 ni bloquear una conversación.

- [x] Reutilizar [el worker](../src/memory/worker.rs) y el motor de la fase 1. En el primer `SessionStart` encolar la indexación en segundo plano. Agrupar solicitudes repetidas del mismo proyecto. Incluir trabajo pendiente en la salida por inactividad y en la comprobación tras liberar el bloqueo. Respetar `worker stop`, mantenimiento, purga y cancelación.
- [x] Detectar altas, modificaciones, borrados y renombrados. Usar los eventos de edición como pistas rápidas y reconciliar con Git en segundo plano al abrir, al cambiar de rama y periódicamente mientras haya actividad. Cubrir cambios externos, preparados y sin seguimiento. Filtrar candidatos por diferencias de Git y metadatos antes de leer el contenido. Comparar huellas antes de repetir el análisis.
- [x] Si cambia una definición, recalcular los enlaces afectados desde las referencias guardadas, incluidos los destinos antes ambiguos. Retirar las referencias a nombres eliminados. Procesar lotes pequeños fuera de la transacción de escritura y publicar cada cambio de archivo y referencias de forma atómica. Mantener la captura y el heartbeat atendidos.
- [x] Mantener una vista del árbol activo por worktree. Revalidar proyecto, generación, rama, commit y política antes de publicar y consultar. [branches.rs](../src/memory/branches.rs) distingue ramas y HEAD separado. Obtener también el commit de una rama normal y contemplar ramas sin commits. Invalidar una generación incompatible antes de mostrar resultados. Descartar trabajos de otra rama.
- [x] Exponer en `code status` estado, revisión, progreso, archivos omitidos, leídos y analizados y último error acotado. Si el índice está incompleto o desactualizado, comunicarlo. Al interrumpir el worker, recuperar el trabajo pendiente sin duplicar filas.

**Cierre.** Ejecutar el ensayo primero con 10.000 archivos y después con 100.000. Tras modificar tres archivos Rust independientes, el contador de análisis marca tres. Con el árbol intacto marca cero. Tras borrar, renombrar, cambiar de rama con MCP abierto o reiniciar a mitad de lote, el resultado final coincide con un índice nuevo del mismo árbol. Ninguna consulta muestra símbolos de la rama anterior.

## Fase 5 · Entregar contexto automático sin ralentizar Codex

**Objetivo.** Recibir pistas útiles al escribir una tarea y conservar el comportamiento actual cuando falten datos.

- [x] En [context.rs](../src/memory/context.rs), añadir a `UserPromptSubmit` hasta tres pistas de alta confianza con ruta, símbolo y motivo. Las coincidencias exactas y los enlaces respaldados por memoria tienen prioridad. Calibrar con los casos de desarrollo. Si sobra poco espacio, reducir pistas. Si la consulta es débil o el índice está ocupado, atrasado o incompleto, omitirlas.
- [x] Preservar el índice inicial de 300 tokens aproximados y la prioridad del pendiente. Compartir el presupuesto de 1.200 por defecto y 2.000 máximo entre recuerdos, pistas y envoltorio. Mantener la precedencia de `$memory-checkpoint`. Al reanudar o compactar, conservar la revalidación de recuerdos y descartar pistas antiguas de código.
- [x] El hook solo encola trabajo o realiza una consulta local acotada al índice listo. Evitar recorridos del repositorio, análisis sintáctico y llamadas a modelos en ese camino. Tratar nombres y rutas como datos. Verificar la petición recibida por el proveedor simulado en [memory_context_e2e.py](../tests/memory_context_e2e.py).
- [x] Proponer `codebase.enabled` en `.codex/memory.json`, activo por defecto en repositorios Git. Desactivarlo debe detener el índice y sus entregas. Respetar las exclusiones, los controles de captura y contexto, y el aislamiento del observador en los automatismos. Reconocer el bloque nuevo en [capture_runtime.rs](../src/memory/capture_runtime.rs) incluso sin bloque `capture`. Actualizar esquema, ejemplo y contrato en `docs/reference/`.

**Cierre.** Comprobar conversación nueva, consulta irrelevante, compactación, desactivación, exclusión añadida después de indexar y base ocupada. En todos los casos Codex puede continuar y la memoria previa conserva sus límites.

Revalidación previa a Fase 6: captura y solicitud de índice se confirman juntas. El caso de omisión pasa con un control y tres demoras forzadas, sin reintentos; [corrección y evidencia](testing/codebase-intelligence-phase5-admission-fix-0.10.0.md).

## Fase 6 · Medir y publicar el candidato de Windows

**Objetivo.** Decidir con evidencia reproducible si 0.10.0 está lista. La tabla conserva las metas fijadas; su resultado medido se registra en el cierre.

**Cierre de evaluación.** El candidato final B22d/B22e pasa los criterios de entrega. Se conserva la [evaluación original de B5](testing/codebase-intelligence-0.10.0.md), con sus metas fallidas, y el [informe de correcciones](testing/codebase-intelligence-fixes-0.10.0.md) registra las mediciones aprobadas. La [instalación real posterior](testing/host-installation-0.10.0.md) acredita datos conservados y MCP operativo en Codex. La publicación externa queda fuera de este trabajo.

| Comprobación | Cómo decidir |
|---|---|
| Calidad de selección | En las 20 tareas reservadas, medir para cada tarea la fracción de rutas imprescindibles que aparecen entre las 10 primeras. Exigir una media ≥ 90 %. Informar también precisión, resultados por idioma y comparación con la referencia. Cero pistas automáticas en las 5 negativas. |
| Escala y latencia | Con 10.000 y 100.000 archivos, ejecutar 100 consultas variadas por acción en una sesión MCP persistente con índice listo. Exigir p95 < 200 ms por acción para contexto e impacto. Registrar por separado arranque en frío, actualización concurrente, tiempo de indexación inicial, RAM máxima y tamaño de la base. |
| Incrementalidad y exactitud | Comprobar 0 y 3 análisis en los casos de fase 4. Comparar rutas, símbolos y relaciones con una reconstrucción limpia. Medir también cuántos archivos se enumeran y se leen. |
| Presupuesto | Medir el resultado explícito completo con [memory-token-counts.rs](../examples/memory-token-counts.rs). Meta de hasta 2.000 tokens en el corpus y respeto del límite MCP de 64 KiB. Verificar los límites configurados de los hooks y p95 ≤ 750 ms para los handlers de inicio, consulta y reinyección en el entorno de referencia. |
| Aislamiento | Cero resultados prohibidos en CLI, MCP y hooks. Cubrir dos proyectos con rutas iguales, worktrees, ramas, cambio de política, enlaces externos, purga y trabajos antiguos. |
| Actualización | Instalar 0.9.0 en un perfil temporal, guardar recuerdos y relaciones, actualizar a 0.10.0 y abrir sesión nueva. Verificar datos, búsqueda, reconstrucción, parada del worker y desinstalación conservando la base. Probar purga en un perfil desechable aparte. |

- [x] Desde la fase 1, mantener alineados `Cargo.toml`, `Cargo.lock`, [manifiesto](../plugins/cdx-mem/.codex-plugin/plugin.json), [build.ps1](../build.ps1), [gestor](../manage-memory.ps1) y ambos launchers fuente en `scripts/memory/`. Declarar memoria 6 y conservar compatibilidad de gestión con 3, 4 y 5. Mantener contexto 2 y protocolo del worker 2 si sus contratos siguen intactos. Revisar [memory_package.py](../tests/memory_package.py), [memory_lifecycle_e2e.py](../tests/memory_lifecycle_e2e.py) y la guía de gestión. Regenerar el paquete desde fuentes.
- [x] Crear `tests/memory_codebase.py` para la prueba rápida de CLI, MCP, hooks e incrementalidad. Integrarla en `build.ps1 -Test`. Ejecutar el ensayo de 100.000 archivos aparte con `scripts/benchmarks/codebase.py`. Reutilizar los perfiles temporales de [memory_branches.py](../tests/memory_branches.py) y el formato de evaluación de [memory_retrieval_corpus.py](../tests/memory_retrieval_corpus.py).
- [x] Ejecutar la suite completa y las mediciones sobre el mismo binario. Separar las comprobaciones de escritorio de las de CLI. Documentar resultados, SHA, omisiones y límites en `docs/testing/codebase-intelligence-0.10.0.md`. Actualizar README y contratos al cerrar. Una prueba bloqueada por clientes incompatibles queda pendiente hasta repetirla en un entorno aislado.

### Comandos de verificación

Los scripts están implementados. Usar el mismo binario candidato y una carpeta de resultados nueva en cada ejecución; los resultados medidos y la decisión de entrega se documentan en el [informe de Fase 6](testing/codebase-intelligence-0.10.0.md).

```powershell
cargo test --release --locked codebase
pwsh -NoProfile -File ./build.ps1 -Test -BinaryPath ./target/release/cdx-mem.exe
py -3 -B tests/memory_codebase.py --suite quality --artifacts target/codebase-quality-01
py -3 -B scripts/benchmarks/codebase.py --sizes 10000 100000 --artifacts target/codebase-scale-01
```

**Decisión de entrega.** Si falla una prueba de aislamiento, migración, purga o vigencia de rama, bloquear la publicación. Si solo falla la selección automática, mantenerla desactivada en el candidato y validar por separado la consulta explícita. Si falla la meta de escala, publicar las mediciones reales del candidato y corregir el cuello de botella antes de anunciar soporte para 100.000 archivos.

### Corrección de los bloqueos de Fase 6

La evaluación B5 anterior se conserva. El [seguimiento de las correcciones](testing/codebase-intelligence-fixes-0.10.0.md) recoge las nuevas mediciones con los mismos corpus, consultas, criterios de cómputo y umbrales.

- [x] Validar recall@10 ≥ 90 % sin adaptar consultas o etiquetas del corpus reservado. B22d alcanza el 90 % en cada idioma.
- [x] Resolver las dos rutas prohibidas en la recuperación explícita y repetir el control de calidad completo. B22d obtuvo cero rutas prohibidas y cinco negativas automáticas sin pistas.
- [x] Reducir a p95 < 200 ms las consultas listas de contexto e impacto en 10k y 100k. B22d midió 26,043 y 13,615 ms en 10k, 56,272 y 13,021 ms en 100k.
- [x] Reducir a p95 ≤ 750 ms los handlers completos de inicio, consulta y reinyección. Las 20 sesiones de B22d midieron 324, 173 y 155 ms. El arranque del worker se admite dentro de la llamada MCP y los cuatro comandos auxiliares se retiraron de la configuración.
- [x] Mantener el resultado MCP completo dentro de 2.000 tokens en los casos medidos, conservando sus datos y el límite de 64 KiB. Máximos de 1.374 tokens y 4.576 bytes en B22d.
- [x] Completar la suite funcional de B22e, con el mismo ejecutable de B22d, y comprobar la integridad de las 94 fuentes y archivos de configuración de B22f, paquete, evidencia y checklists. B22f sólo modifica la espera inicial del lector de una fixture IPC.
- [x] Revalidar IPC con artefactos persistentes después del fallo inicial sin diagnóstico. Conservar el fallo, el recheck y la suite final sin atribuir una causa no demostrada. Una repetición posterior identificó un error de lectura en la espera de la fixture. B22f lo corrige, reproduce el bloqueo con un handle propio y pasa cinco ejecuciones consecutivas sin reintentos.
- [x] Comprobar el transporte de memoria del host después de las pruebas aisladas. Se conserva el fallo inicial `Transport closed`. La instalación real posterior y la revisión de hooks del usuario permitieron validar nueve llamadas MCP en una conversación nueva y consultas reales en este mismo hilo. [Pendiente de reconexión resuelto](testing/host-installation-0.10.0.md).
