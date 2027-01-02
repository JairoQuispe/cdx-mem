# Índice de código de 0.11.0

La CLI ofrece `code index`, `code status`, `code context CONSULTA --limit N` y `code impact ARCHIVO --symbol NOMBRE --depth N --limit N`. El proyecto se resuelve mediante `Scope`; la base se selecciona con las opciones habituales. El worker actualiza el índice de forma incremental y `code index` permite reconciliarlo explícitamente. Contexto selecciona rutas por tarea, nombres o memoria vigente e impacto consulta referencias inversas. Los cuerpos se leen después mediante las herramientas de archivos del agente.

```powershell
cdx-mem --db C:/ruta/pruebas.sqlite3 --project C:/ruta/repositorio code index
cdx-mem --db C:/ruta/pruebas.sqlite3 --project C:/ruta/repositorio code status
cdx-mem --db C:/ruta/pruebas.sqlite3 --project C:/ruta/repositorio code context latest_pending --limit 10
cdx-mem --db C:/ruta/pruebas.sqlite3 --project C:/ruta/repositorio code impact src/memory/retrieval.rs --symbol latest_pending --depth 2 --limit 10
```

## Persistencia y vigencia

SQLite pasa a esquema 6. La migración conserva recuerdos, fuentes, versiones, ámbitos, FTS y grafo. Las tablas `codebase_state`, `codebase_files`, `codebase_symbols` y `codebase_references` son independientes del grafo de recuerdos. La Fase 2 añade el caché `codebase_edges` y `codebase_graph_state`, con índices de entrada y salida, generación del snapshot y versión propia de grafo 2. La Fase 3 introdujo `codebase_fts` y `codebase_context_state`; el candidato corregido utiliza su versión propia 3. Se crean al publicar un índice, sin aumentar el esquema global. Una consulta cuyo caché falta o es incompatible devuelve `needs_reindex` hasta reconstruirlo, sin crear tablas al consultar. Si solo falta el grafo, contexto puede devolver sus semillas con `reference_index_missing` y `truncated`.

El worker y `code index` reconstruyen el caché léxico antiguo a partir de nombres y rutas persistidos, reutilizando los hechos Rust compatibles. La limpieza y el llenado avanzan en lotes de hasta 256 documentos por transacción y conservan un cursor durable ligado al formato destino. Un cursor de otro formato reinicia la limpieza para evitar una publicación mixta. El caché queda incompatible hasta confirmar versión, generación, recuento y estado listo juntos. Durante esa fase, `progress.unit` es `documents`; `enumerated_files` sigue contando entradas reales de Git. La purga elimina también el cursor pendiente.

El índice registra proyecto, generación de publicación, rama y generación de rama, commit disponible, huella de la política, rutas relativas y huellas BLAKE3 de archivos. La consulta rechaza el snapshot anterior al cambiar de rama, commit o política. Los worktrees mantienen índices independientes.

Las lecturas MCP reutilizan la conexión SQLite y el ticket de la sesión. Cada consulta conserva su transacción, las comprobaciones de vigencia y la revalidación final de rutas; no se guardan resultados ni metadatos de archivos entre consultas.

La Fase 4 mantiene el esquema global 6 y añade tablas de trabajo y caché: `codebase_jobs`, `codebase_sessions`, `codebase_hints`, `codebase_work`, `codebase_stage` y `codebase_file_cache`; `codebase_fts_counts` mantiene el recuento del caché FTS. La ampliación de lenguajes usa caché de hechos versión 3 y grafo versión 3; FTS de contexto conserva versión 3. La huella de política invalida los snapshots anteriores y la siguiente reconciliación vuelve a analizar los hechos incompatibles. Se guardan metadatos, huellas y hechos sintácticos sin cuerpos de código. Las tablas están ligadas al proyecto y no convierten sugerencias en recuerdos.

## Reconciliación incremental y worker

El primer `SessionStart` admitido en un repositorio Git encola una solicitud durable; no enumera ni analiza el árbol en el hook. Las solicitudes comparten una fila por proyecto y secuencias de petición para conservar las que llegan durante una publicación. Las pistas de edición contienen hasta dieciséis rutas de metadatos o cabeceras de patch, se filtran por scope y exclusiones y no sustituyen la reconciliación con Git.

La captura del evento y su solicitud de trabajo se confirman en la misma transacción SQLite. Esto elimina el segundo intento de admisión que podía quedarse sin presupuesto después de guardar el evento. Un savepoint aísla los errores opcionales de configuración o caché y conserva la captura; la contención, los conflictos de generación y los fallos al revertir abortan la transacción completa. Los duplicados válidos también pueden reparar una solicitud ausente. El worker arranca después del commit.

La actividad renueva una vigencia de sesenta segundos; mientras se mantiene, el worker puede reconciliar cada cinco segundos. `SessionEnd` cierra esa actividad. La reconciliación contrasta el árbol, el índice de Git y los archivos sin seguimiento; detecta altas, modificaciones, bajas y renombrados, también cuando proceden de otra herramienta. Compara tamaño y fecha de modificación antes de leer y usa la huella BLAKE3 para evitar repetir el análisis de contenido idéntico. Los archivos intactos reutilizan sus hechos.

Las revisiones periódicas mantienen disponible la última publicación completa mientras el worker comprueba la rama, el commit, la política, las rutas y los metadatos. También comprueba las huellas de los archivos que Git marca como modificados o sin seguimiento. Si el índice es compatible y todo sigue igual, actualiza los contadores y la fecha de verificación en una transacción y conserva la generación. La primera indexación, las pistas de edición y las diferencias detectadas siguen el proceso por lotes.

El trabajo prepara hechos en lotes de hasta treinta y dos archivos fuera de la transacción de publicación. El resolver carga metadatos persistidos y recalcula los consumidores afectados, incluidos destinos antes ambiguos. Cada lote publica archivos, símbolos, FTS y referencias de forma atómica. Un hilo de código separado procesa despachos acotados mientras el hilo principal atiende captura, mantenimiento y heartbeat. Se comprueban cancelación y ownership entre pasos y antes de publicar.

La vista se marca no utilizable durante una publicación incompleta; un marcador de vigencia hace que los lectores anteriores también la consideren desactualizada. Rama, generación, commit, identidad, política y ticket se revalidan durante el trabajo y al publicar. Se contemplan HEAD separado y ramas sin commits. Una vista de otra rama no se entrega mientras se reconstruye la actual.

En Windows, desde 0.11.1 el servidor MCP inicia el worker como hijo directo de Codex. Hereda las restricciones del Job del host, sin separar el proceso, crear tareas programadas ni escribir archivos de lanzamiento. Cuando el host termina ese Job, Windows cierra también al hijo. El siguiente evento admitido puede iniciar otro worker y recuperar el trabajo durable válido. Un despacho con coste incierto sigue requiriendo revisión. Los hooks de comando conservan el arranque independiente solo si el Job del host permite la separación.

Ambos modos MCP limitan el entorno y verifican identidad de la base, identidad y contenido del ejecutable, proyecto y generaciones. El registro del worker vuelve a comprobar la generación en la transacción que reclama el trabajo. Las variables de entorno quedan fuera de los argumentos. La identidad y el heartbeat confirman el arranque.

El modo autónomo anterior requiere autorización explícita mediante `CDX_MEM_WORKER_HOST=scheduled` en el entorno de Codex, el servicio Programador de tareas y una sesión iniciada. Registra una tarea temporal del usuario sin triggers, contraseña ni elevación. La tarea valida un archivo privado de un solo uso y se retira al comenzar. Las rutas de base, ejecutable y directorio de trabajo no pueden contener `%` en este modo. Si el arranque falla, el plugin conserva la cola y respeta el modo elegido.

La cola y el progreso sobreviven a una interrupción. El siguiente worker reclama el trabajo válido y reconcilia el estado pendiente sin duplicar archivos, símbolos o referencias. `worker stop` es durable: los hooks pueden dejar solicitudes pendientes, pero no reactivan al worker. `worker start` permite continuarlas; una ejecución explícita de `code index` puede reconciliar sin reactivar el proceso de fondo. Mantenimiento y purga impiden publicaciones con ownership o tickets anteriores; la purga elimina la cola, staging y cachés del proyecto y no los reproduce al rehabilitarlo.

La comprobación de autonomía conserva un handle del proceso y contrasta su identidad antes y después de cerrar la aplicación. La recuperación tras interrumpir el worker se comprueba aparte.

La aceptación de Fase 4 exige un monitor SQLite de solo lectura cada 100 ms, separado de CLI, y un prompt durable en menos de dos segundos mientras la publicación sigue incompleta. Las comprobaciones puras del monitor no acreditan por sí solas la escala ni el cierre de la fase; el [informe de Fase 4](../testing/codebase-intelligence-phase4-0.10.0.md) distingue los resultados por candidato.

Los automatismos se sitúan después de la admisión de captura: respetan los controles de captura y contexto, `codebase.enabled`, exclusiones y el aislamiento del observador y fuentes propias. La reconciliación explícita por CLI conserva su comportamiento respecto a las variables de captura; la política del proyecto sigue siendo aplicable.

## Contexto por tarea y memoria

FTS5 indexa nombres de símbolos, nombres cualificados y rutas, con separación de identificadores `snake_case` y `CamelCase`, normalización de acentos y el scanner acotado de `retrieval.rs`. Conserva términos de programación como `memory`, `session`, `file` y `data`, aunque resulten genéricos para recuperar recuerdos. El selector añade equivalencias finitas de conceptos de programación en inglés y español al consultar. La búsqueda de recuerdos conserva sus filtros. No es un modelo semántico general.

Las coincidencias exactas van primero, también cuando el identificador o la ruta aparecen dentro de una frase. Un ancla exacta válida evita que sus palabras genéricas añadan hermanos por FTS y conserva las asociaciones de memoria y las referencias. Sin anclas, las coincidencias por tarea deben superar el umbral de evidencia. Una pregunta ajena devuelve `results: []`. Se deduplican rutas y se amplía una vez por referencias directas resueltas, indicando el origen con `via`. Una selección de símbolos expande únicamente sus relaciones, uniendo los ordinales si varias anclas pertenecen al mismo archivo. Una ruta exacta conserva la expansión de todo el archivo.

La consulta explícita reconoce además vocabulario técnico bilingüe sobre persistencia, aislamiento, procesos, entrega y otros conceptos. Cada concepto expande como máximo ocho variantes al consultar. Las pistas automáticas conservan el vocabulario anterior y el índice mantiene el formato 3.

La consulta explícita puede reunir los términos de varias funciones del mismo archivo entre los 128 resultados de FTS. El resultado `file_task_match` identifica el archivo y los términos encontrados. Si faltan candidatos individuales y recuerdos, sólo los símbolos cuyo nombre aporta evidencia pueden expandir relaciones. Si ya hay coincidencias parciales por símbolo, otro archivo sólo puede complementar la selección cuando cubre más términos que la mejor coincidencia. Ese complemento tiene menor prioridad y no expande el grafo. Las coincidencias exactas, los recuerdos y las coincidencias completas impiden añadir complementos. Esta regla no genera pistas automáticas.

Cuando un archivo cubre menos de la mitad de la pregunta, necesita tres conceptos distintos, evidencia en al menos dos nombres de símbolo y la mitad de los conceptos observados en FTS. Si cubre al menos la mitad, bastan dos conceptos. La selección explícita compara por separado los símbolos individuales y las coincidencias colectivas. Conserva los de mayor cobertura de cada grupo, incluidos los empates. También conserva las coincidencias colectivas que mencionan el nombre del archivo sin extensión.

Si el conjunto de funciones de un archivo cubre toda la consulta, se pueden seguir las relaciones de las funciones que aportaron términos. Esto incluye consultas con varios números presentes en la ruta. Si el archivo cubre al menos la mitad pero faltan conceptos, una referencia sólo completa el resultado cuando el vecino aporta un término ausente del archivo inicial. Las rutas y los identificadores exactos mantienen su expansión.

El caché conserva segmentos numéricos ASCII, ceros iniciales y tokens alfanuméricos completos. Los números de una consulta actúan como filtros conjuntivos junto a conceptos textuales; un número aislado no abre una búsqueda FTS amplia. La gramática acotada de listado reconoce formas como `show 10 files` y `muestra 10 archivos`, sin derivar `limit` del texto. `show10files` unido conserva su identidad de código. No interpreta cantidades, fechas ni operadores lógicos generales; para buscar varias alternativas pueden usarse sus nombres técnicos exactos.

La consulta recupera al vuelo hasta cinco decisiones o soluciones relevantes con archivos, activas y visibles en la rama actual o compartidas. La clase y presencia de archivos se filtran antes del límite de candidatos; la elegibilidad se comprueba antes del ranking y corte a cinco. Todas las rutas de un recuerdo deben pertenecer al snapshot, superar exclusiones y ser archivos regulares del proyecto. Si alguna es sensible, externa o inexistente, el recuerdo completo no aporta asociaciones. Las asociaciones de recuerdos distintos sirven para desempatar candidatos con la misma fuerza de evidencia, sin desplazar una coincidencia exacta.

`memory_refs` contiene ID, revisión, clase, rama y términos coincidentes. No se copian cuerpos ni citas de recuerdos a la respuesta de código. El modelo de memoria no tiene un campo `verified`: aquí se verifica vigencia, ámbito, identidad y ruta; no se certifica la verdad del contenido ni se trata `source.evidence` como certificación. Los recuerdos y resultados siguen siendo evidencia no confiable. La consulta no guarda sugerencias como hechos. Corregir u olvidar retira inmediatamente el ID y vínculo anteriores sin reconstruir el índice de código.

## MCP y validación compartida

`memory_code` es una herramienta de lectura con tres acciones:

```json
{"action":"context","query":"¿Dónde se priorizan los pendientes al abrir un chat?"}
{"action":"impact","file":"src/memory/retrieval.rs","symbol":"latest_pending"}
{"action":"status"}
```

CLI y MCP usan `CodeRequest` y `CodebaseStore::query`. El proyecto MCP procede de los metadatos del host en cada llamada; los argumentos no admiten un proyecto alternativo. Cada acción rechaza campos ajenos: `query` solo para contexto; `file`, `symbol` y `depth` solo para impacto; estado no admite otros campos. Se rechazan campos desconocidos, rutas externas y límites inválidos. El lector conserva el ticket del cliente MCP durante toda la sesión para impedir que un cliente anterior a una purga renueve su acceso al abrir otra conexión.

La respuesta MCP de `memory_code` contiene el JSON completo en un único bloque `content` de tipo `text`, sin duplicarlo en `structuredContent`. Los clientes deben decodificar ese bloque; no se omiten campos ni resultados para reducir tokens. Las demás herramientas conservan su formato.

Si una consulta explícita de `context` o `impact` coincide con una actualización pendiente y hay un worker registrado y habilitado, la CLI y MCP esperan un segundo fuera de la transacción y repiten la lectura una vez. La nueva lectura comprueba de nuevo la vigencia del índice. La consulta de `status` responde de inmediato y conserva el progreso real.

Si `context` o `impact` devuelve `queued` o `updating` con `reason: reconciliation_pending`, las listas vacías son inconcluyentes. En MCP, `retry_hint` incluye `status_checks`, `max_retries` y un mensaje. La primera vez permite continuar con los archivos, consultar `status` una vez más adelante y repetir la consulta original una sola vez si el estado es `ready`. Si la comprobación o el reintento siguen pendientes, ambos límites valen cero. El agente debe continuar con las herramientas de archivos sin esperar ni sondear el índice.

La conexión MCP comparte el límite entre `context` e `impact` por proyecto e hilo del host. Si falta un hilo válido, se usa el proyecto dentro de esa conexión. Solo una respuesta `ready` de `context` o `impact` restablece el aviso. Un `status` listo puede coincidir con el inicio de otra actualización. El servidor conserva hasta 128 pares pendientes en memoria y, al llegar al límite, recomienda cero reintentos adicionales. La guía no ejecuta ni bloquea consultas y no cambia la salida de la CLI.

El catálogo tiene diez herramientas públicas y dos receptores internos con visibilidad de aplicación. `memory_code` y sus nombres cualificados se excluyen del feedback de captura. Para leer el código, el agente abre el archivo en el rango entregado.

## Resolución Rust

El mapa de módulos cubre `mod`, módulos inline, `#[path]`, `use`, alias y rutas `crate`, `self` y `super`. Cargo metadata se consulta offline, sin dependencias externas y con manifiesto explícito, desde un directorio externo a la configuración del proyecto; no se ejecutan wrappers del repositorio. Las dependencias entre paquetes disponibles se enlazan por identidad del manifiesto, conservando los alias. Si Cargo no está disponible o sus metadatos no aportan raíces utilizables se usan raíces convencionales; los archivos sin raíz se mantienen aislados. La respuesta de impacto con objetivo único incluye `roots_source`, con valor `cargo_metadata` o `conventional_fallback`.

Las aristas conservan el archivo, la línea, el ordinal del símbolo de origen y el contexto de módulo/crate. Un archivo reutilizado por distintos módulos mantiene identidades independientes. Se resuelven destinos inequívocos; los homónimos, imports sin destino conocido, métodos sin tipo de receptor, llamadas dinámicas y macros permanecen inciertos. No se expanden macros ni se infieren tipos. Los bindings locales y genéricos evitan resolver un símbolo global homónimo, también desde funciones anidadas. El sombreado local se aplica conservadoramente a toda la función cuando no se modela su bloque; las llamadas a funciones locales con alcance de bloque no demostrado permanecen inciertas.

## Lenguajes y relaciones estáticas

La CLI, MCP y el worker comparten el mismo despacho por extensión. Rust conserva su parser y resolver existentes. Los parsers Tree-sitter están compilados en el ejecutable: indexar no necesita Python, Node, Odoo ni una conexión a red, y no ejecuta el código del proyecto.

| Archivos | Hechos extraídos |
|---|---|
| `.py` | Clases, funciones, métodos, declaraciones de módulo/clase, imports y llamadas. Para Odoo: `_name`, `_inherit`, claves de `_inherits`, campos, comodelos relacionales y accesos literales a `env`. |
| `.xml` | Identificadores de records, menús y plantillas de Odoo/QWeb; `ref`, `inherit_id`, `parent`, `action`, `t-call`, `t-inherit`, modelos y botones de tipo `object`. Los XML IDs locales se cualifican con el addon de la ruta. |
| `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs` | Funciones, clases, métodos, campos, interfaces, tipos, enums, funciones flecha con nombre, imports, exports y llamadas. |
| `.html`, `.htm` | Elementos con ID, clases utilizadas, referencias locales a recursos y declaraciones en scripts/estilos inline. Los scripts de datos, como JSON, no se interpretan como JavaScript. |
| `.css` | Clases, IDs, propiedades personalizadas, keyframes e imports. |
| `.json` | Claves de objetos, tipos de valores, arrays y rutas con índices y escapes de JSON Pointer; no guarda valores ni sigue `$ref`. |
| `.ps1`, `.psm1`, `.psd1` | Funciones, clases, métodos, propiedades, parámetros, enums y claves de hashtables/manifiestos; no importa módulos ni ejecuta PowerShell. |
| `.md` | Encabezados ATX/Setext, jerarquía y rangos de secciones, etiquetas de enlaces de referencia; excluye prosa, destinos de enlaces y bloques de código. |
| `.java`, `.cs` | Clases, interfaces, records, enums, namespaces/paquetes, métodos, constructores, campos, propiedades e imports declarados, según el lenguaje. No resuelve tipos ni dependencias del compilador. |
| `.csproj`, `.props`, `.targets`, `.slnx` | Elementos de proyecto/solución, grupos, propiedades, targets, imports, paquetes y referencias a proyectos; sin evaluar MSBuild ni abrir destinos. |

Se conservan líneas inicial/final y firmas breves construidas con clase e identificador, sin copiar cuerpos, valores por defecto, textos HTML ni valores de estilo. Los nombres de modelos, XML IDs, rutas de imports, selectores, encabezados Markdown y claves de datos son identificadores estructurales y sí se guardan. Las rutas de otros archivos de texto siguen disponibles sin símbolos cuando los filtros las admiten.

El grafo de fuentes resuelve declaraciones léxicas inequívocas, imports relativos Python/ES y namespaces estáticos, exports explícitos, modelos Odoo y XML IDs presentes en el snapshot. HTML puede enlazar clases de estilos importados directamente. Los imports externos, alias de bundler/`tsconfig`, reexports complejos, llamadas dinámicas, receptores sin tipo, herencia dinámica de Odoo y expresiones XML `eval` no se evalúan ni se adivinan. Los modelos/XML IDs duplicados producen incertidumbre. `impact.name_references` separa modelos, XML IDs y selectores de las llamadas a funciones. No se promete el análisis semántico de un compilador ni la resolución del registro de Odoo en ejecución.

Un archivo con errores sintácticos conserva su ruta y un diagnóstico fijo, sin publicar hechos parciales. Los parsers nuevos tienen dos segundos de presupuesto por fragmento, un máximo de 200.000 nodos recorridos, 64 ámbitos léxicos anidados y nombres cualificados de hasta 4.096 bytes. Las relaciones conservan los límites y cancelación del grafo, con hasta 4.096 pasos por resolución; al agotar un presupuesto no se promueve una resolución parcial.

JSON se valida estrictamente: comentarios, comas finales y JSONC/JSON5 se rechazan. Los nombres cualificados usan `archivo.json#/objeto/lista/0/clave`, con `~0` para `~` y `~1` para `/`. Se conservan claves duplicadas como candidatos distintos; una búsqueda de impacto ambigua no elige una a ciegas. Se admiten hasta 64 niveles de estructura, claves de hasta 512 bytes sin caracteres de control y rutas cualificadas de hasta 4.096 bytes. Un JSON escalar válido conserva su ruta sin símbolos. Los formatos binarios de módulos y las soluciones `.sln` no tienen análisis estructural.

## Salidas

`code index` ejecuta la reconciliación incremental de forma explícita y espera a una vista lista. Devuelve estado, generación y recuentos de archivos, símbolos, enumerados, leídos, analizados y omitidos. `enumerated_files` cuenta las entradas no vacías de `git ls-files` antes del filtrado; puede incluir duplicados del índice de Git. Un árbol intacto no requiere repetir el análisis; tocar metadatos o recibir una pista puede provocar una lectura sin análisis si la huella sigue igual. El parseo ocurre fuera de la transacción de escritura. El ticket de ciclo de vida, la identidad y la política se revalidan al publicar.

`code status` y `memory_code` con acción `status` devuelven el estado y los recuentos de la vista, además de `phase`, `revision`, `progress` y `last_error` cuando existe trabajo de código. `progress` contiene `completed`, `total`, `pending` y `unit`: una solicitud encolada usa `request`; las fases de procesamiento usan `files`. El progreso corresponde a la fase actual y no es un porcentaje global de todo el trabajo.

`last_index_enumerated_files`, `last_index_read_files`, `last_index_analyzed_files` y `last_index_skipped_files` describen la última reconciliación completada; `analyzed_files=0` describe la consulta actual. El recuento enumerado es `null` si un caché anterior todavía no lo registró; consultar el estado no lo migra. Estos metadatos derivados se incorporan al siguiente índice sin cambiar el esquema global 6. `last_error` es un diagnóstico acotado. Las fases de trabajo son `queued`, `planning`, `scanning`, `graph`, `publishing` y `ready`; una invalidación o fallo puede dejar el trabajo `paused` o `error`.

`code context` devuelve `state`, `reason`, `results`, `truncated` y `analyzed_files=0`. Cada ruta incluye el símbolo representativo, nombre cualificado, clase, firma compacta y líneas inicial y final; explica la selección mediante `reason`, `matched_terms`, `memory_refs` y `via` cuando procede. Una coincidencia de archivo sin símbolos devuelve la ruta y rangos nulos. Los motivos son `exact_match`, `exact_path`, `task_terms`, `relevant_memory` y `direct_reference`.

`code impact` requiere una ruta relativa del proyecto y un nombre simple o cualificado. Devuelve el objetivo, `callers` con distancia y `path_edges`, `imports`, `name_references`, `uncertain`, `related_tests`, `examined_edges`, `truncated` y `analyzed_files=0`. Empieza por llamadas directas y amplía hasta dos saltos, deduplicando ciclos. Referenciar una función como valor no convierte esa referencia en llamada. Los candidatos inciertos no se recorren como consumidores confirmados. Las pruebas sugeridas llevan `reason: proximity`; no demuestran cobertura. Un objetivo inexistente o ambiguo devuelve ese motivo y no elige una definición arbitraria.

Los estados de la vista son `missing`, `ready`, `stale`, `queued`, `updating`, `paused`, `error`, `disabled`, `blocked` y `unavailable`. Las consultas añaden `needs_reindex` si falta un caché compatible. Un estado sin vista utilizable devuelve resultados vacíos, sin mezclar lotes de generaciones distintas. Una política ilegible o inválida produce un error sin entregar resultados anteriores.

## Límites y exclusiones

La enumeración usa `git ls-files -z --cached --others --exclude-standard` y contrasta modos de Git para excluir enlaces y submódulos. Rechaza componentes con symlinks o puntos de reanálisis de Windows y contrasta la ruta del handle antes de leer contenido. Aplica exclusiones y filtrado de rutas sensibles al indexar y al entregar.

Se omiten binarios, UTF-8 inválido, archivos mayores de 2 MiB y directorios de artefactos conocidos. `src/bin` se conserva. Un Rust incompleto mantiene su ruta y un diagnóstico fijo. Las firmas excluyen atributos, cuerpos y valores literales. El filtrado de credenciales reutiliza las heurísticas existentes y no garantiza reconocer cualquier secreto posible.

Las consultas admiten texto de hasta 4.096 bytes y una respuesta de hasta 64 KiB. Contexto devuelve diez rutas por defecto, con límite de 1 a 15 aplicado a rutas distintas. Examina hasta 128 candidatos por fuente (exacta, FTS y archivos de memoria), hasta 15 semillas de expansión y 256 aristas. El índice FTS se acota a un millón de documentos. Impacto admite límite de 1 a 20 por colección, profundidad 1 o 2 (2 por defecto), examina como máximo 256 aristas y visita hasta 64 nodos. La construcción del grafo limita contextos de módulo a 200.000, símbolos a 500.000 y referencias a 1.000.000; también limita la expansión auxiliar de módulos e imports. Cada resolución dispone de 4.096 pasos y hasta 32 estados de expansión; si se agotan, descarta los candidatos parciales y conserva la incertidumbre. `truncated` advierte de un recorte del índice o de la consulta. Las operaciones Git tienen un límite de salida de 32 MiB y un timeout de 15 segundos. Estos límites no acreditan latencia ni calidad semántica.

## Activación y entrega automática

El bloque `codebase` de `.codex/memory.json` admite `enabled` (booleano, predeterminado `true`), `include_paths` y `exclude_paths` (listas vacías por defecto). Cada lista admite hasta 128 globs relativos, de 1 a 4.096 bytes. `*` no atraviesa directorios, `**` sí, `?` representa un carácter y `{py,xml}` permite alternativas. Se normalizan los separadores de Windows; la comparación en Windows no distingue mayúsculas. Las rutas absolutas, ascensos `..`, globs inválidos y tipos incorrectos se rechazan antes de entregar resultados. Usa `carpeta/**` para excluir su contenido.

Una inclusión vacía admite todos los archivos que superan los filtros existentes. Una lista no vacía admite la unión de sus patrones, y una exclusión siempre gana. Estos filtros se comprueban al encolar pistas, reconciliar, publicar y consultar. Un cambio invalida el snapshot antes de entregar más resultados. Se siguen respetando `.gitignore`, los submódulos, enlaces, límites de tamaño y exclusiones de `capture`; una inclusión no puede saltarse esas protecciones. Las nuevas exclusiones de `codebase` no alteran la captura de eventos.

El [ejemplo de Odoo](codebase.odoo.config.example.json) selecciona únicamente `custom_addons/**/*.py` y `custom_addons/**/*.xml`, excluyendo `odoo-src/**`. El [ejemplo de escritorio](codebase.desktop.config.example.json) selecciona las extensiones soportadas en todo el proyecto. Fusiona el bloque con `.codex/memory.json` sin sustituir los demás ajustes.

Sin configuración, el índice automático solo se activa en repositorios Git. `{"codebase":{"enabled":false}}` detiene el trabajo de indexación y las entregas de código; las consultas manuales informan del estado desactivado. No borra los recuerdos ni sus entregas. El bloque se reconoce aunque falte `capture`, tanto solo como combinado con `observer` y `context`. Un bloque explícito `capture` conserva la compatibilidad con otros metadatos de raíz; sin él solo se permiten esos bloques conocidos o la forma directa histórica de captura.

La captura desactivada, `CDX_MEM_CAPTURE=0`, el contexto desactivado, `CDX_MEM_CONTEXT=0` y `CDX_MEM_OBSERVER=1` impiden los automatismos de código. Los controles de proyecto y generación continúan vigentes. Una exclusión añadida después de indexar invalida la política anterior antes de entregar datos.

`UserPromptSubmit` añade como máximo tres pistas de alta confianza al [contexto automático](context-contract.md#pistas-de-código-en-0100), dentro del presupuesto compartido con los recuerdos. La consulta usa la conexión local y un snapshot listo y vigente, sin análisis ni recorrido del repositorio en el hook. Se omiten pistas con evidencia débil o con índice ocupado, atrasado, incompleto o en actualización. Las pistas no se persisten ni se recuperan al compactar o reanudar.

## Purga y compatibilidad

La purga elimina los datos de código, la cola, el staging y los cachés del proyecto y conserva los demás proyectos. Las claves foráneas y los guards de generación mantienen el vínculo entre archivos, FTS y aristas. Un escritor con ticket anterior a la purga no puede publicar después de purgar ni después de rehabilitar el proyecto.

El paquete declara 0.11.0, memoria 6, contexto 2 y worker 2. Los launchers y el gestor admiten también los esquemas anteriores para administrar actualizaciones. Las comprobaciones existentes de clientes impiden migrar o purgar con runtimes antiguos no atribuibles. Compilar no actualiza la instalación activa.
