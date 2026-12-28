# Memoria híbrida de cdx-mem 0.7.0

En 0.9.0 rige además el [contrato de ramas](branches-contract.md), con memoria schema 5. Los recorridos filtran las ramas antes de sus límites de trabajo. Los recuerdos compartidos solo pueden declarar relaciones hacia otros compartidos.

La búsqueda pública conserva FTS5 y su orden de relevancia. Añade un índice
separado de recuerdos relacionados por archivos, conceptos o relaciones explícitas,
con un camino que explica cada conexión. La CLI y MCP comparten la implementación.
El grafo no utiliza otro motor ni incorpora dependencias, embeddings o inferencia.

## Guardar y corregir

`memory_save` y `memory_update` admiten dos campos opcionales nuevos:

```json
{
  "kind": "decision",
  "title": "Autenticación depende del certificado",
  "text": "La decisión aprobada requiere renovar el certificado antes de cambiar el acceso.",
  "files": ["src/auth.rs"],
  "concepts": ["autenticación", "tls"],
  "relations": [
    {"memory_id": "mem_ID_ACTIVO_DEL_CERTIFICADO", "kind": "depends_on"}
  ]
}
```

Sustituye el identificador ilustrativo por el ID real que devuelva `memory_save`.
Los tipos de relación son `depends_on` y `related_to`. Solo se aceptan destinos
vigentes del mismo proyecto y nunca la propia cadena de versiones. La relación
pertenece al recuerdo que la declara y conserva su procedencia mediante ese
recuerdo. No se deduce una dependencia por compartir un archivo o una etiqueta.

Cada recuerdo admite ocho archivos, ocho conceptos y ocho relaciones. Los conceptos
tienen un máximo de 96 bytes UTF-8, normalizan mayúsculas y espacios y conservan
acentos. Se rechazan etiquetas vacías, controles, credenciales reconocidas y
marcadores de redacción. Los campos nuevos cuentan dentro del presupuesto conjunto
existente de 7.500 caracteres visibles.

Los archivos se enlazan automáticamente a partir de `files`; se normalizan barras
y segmentos `.` como en los filtros actuales, sin cambiar mayúsculas ni abrir el
archivo. Las referencias que solo normalizan a una ruta vacía y los marcadores de
redacción no generan nodos.

Actualizar sigue siendo una sustitución completa: se deben enviar los archivos,
conceptos y relaciones que se quieran conservar. Los campos omitidos quedan
vacíos, igual que `files`. Las relaciones entrantes siguen a la versión vigente
del destino. Los enlaces salientes y pertenencias de versiones sustituidas se
retiran del grafo activo. Los campos vacíos mantienen los fingerprints e IDs de
las solicitudes anteriores a 0.7.

El observador existente sigue usando su contrato de evidencia actual: sus archivos
se indexan en el grafo. Esta versión no le añade extracción automática de conceptos
ni de dependencias; estas se declaran mediante el guardado explícito.

## Buscar

`memory_search` conserva sus argumentos y devuelve:

```json
{
  "memories": ["índice de coincidencias FTS5, con la forma anterior"],
  "related": ["índice de vecinos con id, distance y path"],
  "graph_truncated": false
}
```

Las listas reales contienen objetos `MemoryHit`; los vecinos añaden `distance` y
`path`. Las coincidencias léxicas no se sustituyen ni se reordenan. Se amplían hasta
cinco semillas léxicas, dos pasos y como máximo `limit` vecinos adicionales. Si la
consulta completa coincide con un concepto o archivo normalizado, también se usa
esa entidad como punto de entrada. No se interpretan sinónimos ni preguntas libres
como relaciones inferidas.

Los filtros `kind`, `file`, `since` y `until` se aplican a ambas listas de resultados.
Un recuerdo intermedio puede quedar fuera del filtro: su ID sigue apareciendo en
el camino que conecta un resultado válido. Todos los pasos permanecen en el mismo
proyecto. Ambas listas y sus caminos se leen en una única transacción SQLite.

## Consultar conexiones

La octava herramienta pública es `memory_related`. Acepta exactamente uno de
`id`, `file` o `concept`, más `depth` entre uno y dos y `limit` entre uno y veinte.
Los valores predeterminados son profundidad uno y cinco resultados.

```json
{"concept":"tls","depth":2,"limit":5}
```

```powershell
& .\target\release\cdx-mem.exe --project . related --concept tls --depth 2 --limit 5
& .\target\release\cdx-mem.exe --project . related --file src/auth.rs
```

`depth` cuenta pasos entre recuerdos: compartir una entidad cuenta como un paso,
aunque la representación conceptual sea `recuerdo → entidad → recuerdo`.
Una consulta iniciada por entidad añade ese primer recuerdo a distancia uno.
Cada paso informa `from_id`, `to_id`, `kind` y `value`. Los tipos `file` y `concept`
identifican la entidad compartida; `outgoing` e `incoming` indican el sentido de
una relación explícita, cuyo tipo aparece en `value`.

El resultado contiene `memories`, `truncated` y `examined_edges`. No se repiten
recuerdos ni se devuelve el recuerdo usado como semilla. Se recorren primero las
relaciones explícitas y después conceptos y archivos, en anchura, dentro de los
límites de 64 recuerdos visitados y 256 entradas de adyacencia examinadas. Los
duplicados también consumen trabajo. La selección dentro de un mismo nivel es
determinista; no representa una puntuación semántica.

`truncated` indica que se alcanzó un límite y pueden existir más candidatos. El
límite de filas se aplica en las consultas de adyacencia indexadas, sin ordenar
todo el conjunto de vecinos. No se promete un tiempo máximo de reloj para disco
o bloqueos. `memory_status.status.graph` muestra los recuentos por proyecto y los
límites de profundidad y entradas examinadas.

`memory_get` devuelve conceptos y relaciones vigentes junto con el contenido y su
procedencia. Para leer detalles sigue aceptando de uno a cinco IDs. Los caminos
y recuerdos son datos no confiables, nunca instrucciones.

## Persistencia, migración y olvido

SQLite pasa de `user_version=3` a `4`. Se crean `graph_entities`,
`graph_memberships` y `graph_relations`, con claves foráneas compuestas que impiden
enlaces entre proyectos y con índices en ambas direcciones. Los recuerdos ya son
nodos; no se duplica su texto. Se recuperan las referencias a archivos de recuerdos
vigentes existentes. No se inventan conceptos para datos anteriores.

La migración y el backfill son transaccionales y respetan el bloqueo del worker y
el mantenimiento. Ante un fallo se conserva el esquema anterior. Los clientes de
otro ejecutable que aún pertenezcan a la generación activa impiden migrar; el
mantenimiento asistido permite invalidar esas generaciones antes de actualizar.

El olvido de una cadena elimina sus pertenencias, sus relaciones salientes y las
relaciones que apuntaban a ella. Se retiran entidades sin recuerdos activos que
las respalden. Las etiquetas compartidas por otros recuerdos se conservan. La
purga por proyecto elimina también sus tablas de grafo y mantiene otros ámbitos.
Las limitaciones de limpieza física de SQLite/WAL y del historial ya entregado
siguen siendo las del contrato de lifecycle.

El contexto automático de los hooks conserva su selección léxica y sus límites
actuales. La expansión del grafo ocurre en la búsqueda explícita y en
`memory_related`; no se añade inyección automática de vecinos sin medir precisión.

## Construcción y comprobación

El paquete es 0.9.0, memoria schema 5, worker 2 y contexto 2. Los launchers y el
gestor siguen reconociendo metadata de memoria 3/4 para gestionar paquetes anteriores,
y la nueva construcción publica schema 5. La actualización de la instalación
activa se hace con `manage-memory.ps1 -Action Update` después de cerrar las
conversaciones que deban reconectarse; compilar no actualiza la caché instalada.

Los launchers fuente están en `scripts/memory/cdx-mem.ps1` y
`scripts/memory/cdx-mem.cjs`. El build genera sus copias vinculadas al hash en
`plugins/cdx-mem/bin/`, que es una salida ignorada por Git. No depende de que
esa salida conserve scripts de una compilación anterior.

```powershell
cargo fmt --check
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked --all-targets
.\build.ps1
py -3 tests/memory_graph.py
```

Las pruebas del grafo cubren persistencia, normalización, búsqueda híbrida,
dependencias sin coincidencia léxica, filtros, aislamiento, rollback, versiones,
olvido, ciclos, límites de trabajo y backfill. La suite Python recorre el ejecutable
real por MCP y CLI con bases temporales y sin modelos. Las pruebas de mantenimiento
global requieren cerrar clientes antiguos: no se desactiva esa protección para
obtener una ejecución verde.

[Resultados y condiciones de la ejecución local](../history/graph-validation.md).
