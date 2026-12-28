# Memoria con FTS5 frente a memoria con FTS5 y grafo en SQLite

**Resultado local:** conservar FTS5 y añadir relaciones tiene sentido para
recuperar dependencias conocidas. Con 100.000 recuerdos, el índice de relaciones
reduce la mediana de la consulta por entidad de 23,60 a 14,22 ms. La búsqueda
léxica permanece prácticamente igual. El candidato ocupa un 27,7 % más y su carga
inicial tarda un 53,9 % más. Estas cifras no incluyen generar el grafo con IA.

## Qué se compara

Se compara la memoria actual con una variante que conserva FTS5 y añade un grafo
de entidades y relaciones en la misma base SQLite. No requiere un motor de grafos
externo. La prueba es un experimento de almacenamiento y consultas; no modifica
el plugin ni su base real.

La base de referencia usa el SQL `SCHEMA` de `src/memory/store.rs`, incluidos sus
índices, tabla FTS5, triggers, versiones y procedencia. La consulta léxica reproduce
la selección, fragmentos y orden BM25 de `memory_search` para una sola palabra.
No ejecuta el control de lifecycle ni el resto del servidor Rust.

El candidato añade tres tablas:

- `entities`: conceptos, módulos y archivos identificados por proyecto.
- `memory_entities`: relaciones entre recuerdos y entidades, con índices para
  consultar en ambas direcciones.
- `entity_edges`: relaciones dirigidas entre entidades, consultables mediante
  `WITH RECURSIVE`.

Los recuerdos también son nodos del grafo. El prototipo representa la pertenencia
a una entidad y una relación genérica entre entidades; no implementa una ontología
ni un sistema de inferencia.

```mermaid
graph LR
    M[Recuerdo] -->|menciona| A[Módulo A]
    M -->|afecta a| F[Archivo]
    A -->|relacionado con| B[Módulo B]
    R[Otro recuerdo] -->|menciona| B
```

## Datos y método

- 1.000, 10.000 y 100.000 recuerdos sintéticos en un proyecto.
- Los mismos textos, identificadores, fechas y fuentes en ambas variantes.
- 704 entidades: 128 módulos, 512 archivos y 64 conceptos.
- Tres relaciones recuerdo-entidad por recuerdo. Entre módulos hay conexiones
  cíclicas; además un concepto se conecta a los 128 módulos como caso de alta
  conectividad. Los recuentos exactos constan en `results.json`.
- SQLite 3.53.4 mediante la biblioteca estándar de Python 3.15.2; Windows 10
  19045, Intel Xeon E5-2670 v3 a 2,30 GHz, 24 procesadores lógicos y unos 31,9 GiB
  de RAM visibles.
- `WAL`, `synchronous=FULL` y `secure_delete=ON`, como en el almacenamiento del
  plugin. Se ejecuta `ANALYZE` en ambas variantes.
- Un cliente, conexiones abiertas y consultas precalentadas. No se vacía la caché
  del sistema operativo; se conserva el tamaño de caché predeterminado de SQLite.
- 80 mediciones por consulta y variante: 16 entradas por cinco repeticiones.
  Se alterna el orden de las variantes. La carga completa tiene una sola medición
  por variante y tamaño; las escrituras individuales tienen 40 muestras.
- Los tiempos incluyen ejecutar SQL y recoger los resultados en Python. La carga
  excluye generar textos y extraer relaciones; incluye insertar las relaciones
  recuerdo-entidad y termina después del commit.
- El tamaño se mide después de la carga inicial y de un checkpoint, antes de las
  escrituras de prueba. No incluye WAL transitorio ni tablas de captura/observador.

Se miden cinco situaciones:

1. Búsqueda léxica selectiva, con cinco resultados y orden BM25.
2. Búsqueda de una palabra que aparece en todos los recuerdos, también con BM25.
3. Búsqueda sin coincidencias.
4. Recuperación por una entidad conocida, con cinco identificadores ordenados por
   fecha. Se verifica que FTS5 y el índice de relaciones entreguen lo mismo; esta
   consulta no compara el ranking semántico ni BM25.
5. Búsqueda léxica más expansión del grafo a dos saltos. La base entrega hasta cinco
   recuerdos directos; el candidato entrega esos cinco y hasta veinte recuerdos
   relacionados. Es trabajo adicional y no una comparación de resultados iguales.

También se miden recorridos de uno, dos y tres saltos y el nodo de alta
conectividad. El número máximo devuelto es veinte; ese límite no equivale a un
límite del número de candidatos examinados.

## Resultados

Ejecución del 27 de diciembre de 2026, iniciada a las 15:34:22 UTC. `p50` es la
mediana; `p95` es el percentil 95 de las muestras. Las diferencias pequeñas no
establecen una mejora reproducible fuera de este ensayo.

### Consultas con 100.000 recuerdos

Todas las cifras están en milisegundos.

| Consulta | FTS5 p50 | FTS5 p95 | FTS5 + grafo p50 | FTS5 + grafo p95 |
|---|---:|---:|---:|---:|
| Texto selectivo, cinco resultados | 36,10 | 38,34 | 35,92 | 38,27 |
| Palabra presente en todos los recuerdos | 1.424,75 | 1.563,76 | 1.412,50 | 1.521,62 |
| Texto sin coincidencias | 0,050 | 0,071 | 0,050 | 0,070 |
| Entidad identificada, cinco IDs por fecha | 23,60 | 27,82 | 14,22 | 16,66 |
| Texto más relaciones a dos saltos (*) | 38,00 | 45,57 | 40,32 | 47,35 |

(*) La referencia devuelve cinco coincidencias directas. El candidato conserva
esas coincidencias y añade hasta veinte recuerdos relacionados. No son resultados
equivalentes: la diferencia de mediana es 2,32 ms en este caso. Las otras cuatro
filas verifican igualdad de resultados.

La consulta por entidad conocida reduce su mediana un 39,8 % en esta escala.
El beneficio corresponde a una búsqueda estructurada con relaciones ya creadas;
no mide la interpretación de lenguaje natural. Las búsquedas léxicas selectiva y
masiva muestran diferencias inferiores al 1 % en este tamaño.

### Escalado de consultas

Medianas en milisegundos; cada celda muestra `FTS5 / FTS5 + grafo`.

| Recuerdos | Texto selectivo | Entidad identificada | Texto y expansión a dos saltos (*) |
|---:|---:|---:|---:|
| 1.000 | 0,216 / 0,227 | 0,095 / 0,037 | 0,243 / 1,225 |
| 10.000 | 3,283 / 3,277 | 1,898 / 0,992 | 3,071 / 5,297 |
| 100.000 | 36,104 / 35,918 | 23,603 / 14,217 | 37,998 / 40,323 |

La expansión añade trabajo: la proporción sobre el coste de la búsqueda directa
depende del tamaño de la base y del plan de consulta. No hay un multiplicador
constante aplicable a cualquier carga.

### Escrituras con 100.000 recuerdos

Mediciones de transacciones individuales con commit durable, en milisegundos.
La corrección cambia texto y una relación; el olvido limpia también las relaciones
del recuerdo de prueba.

Son microtransacciones SQL del experimento. La corrección actualiza una fila;
`memory_update` del plugin crea una versión y la enlaza con la anterior. Por tanto,
estos números no son mediciones de las herramientas MCP de corrección y olvido.

| Operación | FTS5 p50 | FTS5 p95 | FTS5 + grafo p50 | FTS5 + grafo p95 |
|---|---:|---:|---:|---:|
| Guardar | 8,90 | 21,40 | 9,01 | 21,77 |
| Corregir | 157,75 | 189,20 | 163,54 | 197,99 |
| Olvidar | 157,11 | 199,34 | 159,73 | 199,61 |

Las escrituras individuales muestran un coste adicional pequeño frente al coste
que ya tiene la referencia. En esta prueba corregir y olvidar cuestan mucho más
que insertar en las dos variantes. No se ha perfilado por separado cada trigger
ni cada operación de disco.

### Carga y espacio

La carga inserta los recuerdos y fuentes en una sola transacción; el candidato
inserta también tres relaciones por recuerdo. Las entidades y conexiones entre
entidades se preparan antes de medir. La generación de relaciones no está incluida.

| Recuerdos | Carga FTS5 (s) | Carga con grafo (s) | FTS5 (MiB) | Con grafo (MiB) |
|---:|---:|---:|---:|---:|
| 1.000 | 0,179 | 0,234 | 1,73 | 2,27 |
| 10.000 | 2,557 | 3,623 | 16,54 | 21,26 |
| 100.000 | 28,062 | 43,185 | 170,19 | 217,25 |

Con 100.000 recuerdos, la carga pasa de unas 3.564 a 2.316 inserciones por segundo
en este ensayo. La diferencia de espacio es 47,06 MiB. El grafo contiene 300.000
relaciones recuerdo-entidad y 382 conexiones entre entidades.

![Consultas por entidad y espacio por escala](../../target/memory-fts5-graph/run-il0_7782/comparison.png)

### Recorridos del grafo

Medianas para 100.000 recuerdos, con hasta veinte recuerdos devueltos:

| Recorrido | p50 (ms) | p95 (ms) |
|---|---:|---:|
| Un salto | 3,215 | 3,512 |
| Dos saltos | 1,229 | 1,415 |
| Tres saltos | 0,691 | 0,845 |
| Concepto conectado a los 128 módulos, un salto | 0,409 | 0,454 |

El orden de estas cifras no significa que ampliar un grafo siempre abarate el
recorrido. Aquí se devuelven solo veinte recuerdos recientes: al ampliar la
selección aparecen suficientes coincidencias antes, con el plan de SQLite elegido
para estos datos. La topología de entidades es pequeña y fija. Los planes se
conservan para que no se confunda este caso con una evaluación de grafos arbitrarios.

### Interpretación para el plugin

FTS5 sigue siendo la vía para buscar texto. Las relaciones añaden una vía útil
cuando la petición requiere conectar recuerdos con archivos, módulos o hechos
relacionados, aunque esos recuerdos no compartan palabras. Por ejemplo, recorrer
`autenticación → depende de → certificado` permite consultar notas del certificado
desde una entidad de autenticación previamente identificada.

La recomendación es conservar FTS5 y, si esas consultas son necesarias, añadir
relaciones acotadas con fuentes verificables. Los números no justifican reemplazar
el buscador por un grafo para mejorar cualquier petición. Antes de incorporarlo
haría falta medir extracción, resolución de entidades y calidad sobre preguntas
independientes del diseño del grafo.

Evidencia de esta ejecución:

- [Resultados, muestras y planes de consulta](../../target/memory-fts5-graph/run-il0_7782/results.json).
- [Gráfica](../../target/memory-fts5-graph/run-il0_7782/comparison.png).
- [Script de la gráfica](../../target/memory-fts5-graph/run-il0_7782/plot.ps1).

El resultado registra los SHA-256 del script y del archivo fuente del esquema.
Los archivos de `target/` son artefactos locales regenerables; las tablas anteriores
conservan la comparación aunque se limpie ese directorio.

## Comprobaciones

La prueba verifica igualdad de las consultas equivalentes, recorridos contra un
oráculo BFS en Python, ciclos acotados, entidades inexistentes, filtrado de lecturas
por proyecto, exclusión de recuerdos olvidados, borrado en cascada y los controles
`integrity_check` y `foreign_key_check` de SQLite. Los planes de consulta y las
muestras individuales se guardan junto con los resultados.

El ensayo de olvido invalida el recuerdo sintético y limpia su texto, fuente y
relaciones. No reproduce todas las operaciones de olvido o purga del plugin.

## Límites de la comparación

No son tiempos completos de Codex, MCP, hooks, inicio de procesos ni del ejecutable
Rust. El SQLite enlazado con el ejecutable distribuido puede ser de otra versión.
No se han medido concurrencia, caché fría, otros discos ni cargas reales.

Las entidades y sus relaciones están dadas de antemano. El candidato recibe un
identificador conocido; no se incluye el coste de reconocer entidades a partir de
una petición libre, extraer relaciones con un modelo, validar su veracidad,
resolver sinónimos o corregir el grafo cuando cambian los hechos. Tampoco se mide
su consumo de tokens ni facturación.

El grafo sintético tiene 704 entidades y hasta 100.000 recuerdos, no 100.000
entidades interconectadas. Los textos y las pertenencias tienen una distribución
uniforme. Las colas de latencia dependen del equipo y de la sincronización del
disco. Una sola ejecución no establece una garantía de rendimiento.

Los recorridos se limitan por profundidad y usan `UNION` para eliminar estados
repetidos. Para llevarlo a producción harían falta presupuestos de candidatos y
tiempo, procedencia de cada relación, coherencia con versiones y olvido, y la
validación de aislamiento en cada escritura. Los autocontroles del experimento no
certifican esa implementación de producción.

Un grafo ayuda a recorrer relaciones existentes. Esta prueba no demuestra una
mejora en recuperación semántica, paráfrasis, precisión ni recuerdo sobre consultas
humanas independientes.

## Reproducir

Desde la raíz del repositorio:

```powershell
py -3 scripts/benchmarks/fts5-graph.py
```

Cada ejecución crea un directorio nuevo bajo `target/memory-fts5-graph/`; solo usa
datos sintéticos. No carga credenciales ni invoca Codex o modelos. Para comprobar
rápidamente el recorrido del script:

```powershell
py -3 scripts/benchmarks/fts5-graph.py --sizes 256 --repeats 1 --write-samples 3
```

## Fuentes técnicas

- [Código del almacenamiento](../../src/memory/store.rs).
- [Consulta pública actual](../../src/memory/access.rs).
- [Script reproducible](../../scripts/benchmarks/fts5-graph.py).
- [FTS5 y su ranking](https://www.sqlite.org/fts5.html).
- [Grafos con tablas, índices y consultas recursivas de SQLite](https://www.sqlite.org/lang_with.html#queries_against_a_graph).
