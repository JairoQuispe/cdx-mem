# Memory Branches en 0.9.0

La identidad del proyecto sigue siendo el directorio verificado. El ámbito de rama se aplica dentro de ese proyecto. La implementación usa SQLite, Git y las dependencias existentes.

## Guardar y recuperar

`memory_save` omite `scope` para guardar en la rama actual. `scope: "project"` guarda conocimiento compartido. `scope: "branch"` exige un repositorio Git. Un directorio sin Git guarda en el ámbito compartido cuando se omite `scope`.

`memory_update` conserva el ámbito de su versión anterior. Puede omitir `scope` o declarar el mismo ámbito. El cambio al ámbito compartido se realiza mediante promoción. Una escritura compartida solo acepta relaciones con otros recuerdos compartidos. Una escritura de rama acepta relaciones con recuerdos compartidos o de su propia rama.

Los resultados incluyen `branch`, con `null` para recuerdos compartidos. El detalle incluye `archived`. FTS, grafo, lectura individual y conjunta, línea temporal, recuperación automática y prioridad de pendientes usan el mismo filtro. El grafo filtra sus adyacencias antes del límite y ningún camino atraviesa recuerdos de otra rama. Un cursor de línea temporal queda vinculado a su rama.

El ámbito se vuelve a resolver en cada operación. Una conexión MCP abierta sigue los cambios de rama. Los handlers de contexto abren una época nueva al cambiar de rama y descartan las selecciones anteriores del actor. La información que el modelo ya recibió puede permanecer en su historial. Para trabajar con un historial limpio, abre una conversación nueva tras cambiar de rama.

## Promoción explícita

Después de verificar la integración, utiliza `memory_branches` con `{"action":"promote","id":"mem_ID"}`. La CLI equivalente es `branches promote mem_ID`.

La promoción crea una revisión compartida de la misma cadena. Conserva contenido, archivos, conceptos, relaciones compartidas, fuente y citas del observador. Las repeticiones devuelven la revisión vigente compartida. Promueve primero los destinos de relaciones específicas de rama. Una promoción con dependencias aún privadas falla sin cambios parciales. Puede promoverse un recuerdo archivado si se conserva su versión activa.

La integración de Git no promueve recuerdos automáticamente. La comprobación de qué hechos siguen siendo válidos corresponde a la solicitud explícita y al agente que la ejecuta. Las decisiones compartidas anteriores mantienen su propia cadena, incluso si tratan del mismo tema.

## Archivado e historial

Al volver a consultar, guardar o recibir contexto se detectan las ramas locales eliminadas y se marcan sus versiones como archivadas. Los cuerpos y la procedencia permanecen en SQLite. Los recuerdos compartidos continúan disponibles. Las referencias remotas no impiden el archivado de una rama local eliminada.

`memory_branches` admite estas acciones.

| Acción | Argumentos | Resultado |
|---|---|---|
| `status` | Ninguno adicional | Rama actual, estado de HEAD y hasta 128 grupos de recuerdos por rama/archivo. |
| `history` | `branch`, `limit` opcional entre 1 y 20, `before_row` opcional | Índice de versiones, incluyendo sustituidas y archivadas, en orden de inserción inverso. `next_before_row` permite continuar. |
| `get` | `id` | Detalle de una versión del proyecto, incluyendo archivadas y sustituidas. |
| `promote` | `id` | Nueva revisión compartida o la vigente si ya se promovió. |

La CLI expone `branches status`, `branches history NOMBRE --limit 10 --before-row FILA`, `branches get ID` y `branches promote ID`.

Recrear un nombre detectado previamente como eliminado conserva las versiones anteriores archivadas y permite guardar recuerdos nuevos. Renombrar una rama se trata como eliminar el nombre anterior y crear otro. El historial anterior se consulta explícitamente. Si una rama se elimina y recrea entre dos operaciones de memoria, no puede detectarse ese intervalo y se conserva su ámbito previo.

`memory_forget` acepta un ID explícito del proyecto, también archivado, y elimina el contenido recuperable de toda la cadena. El historial excluye las versiones olvidadas. La purga sigue abarcando todo el proyecto, con todas sus ramas, y conserva los demás proyectos.

## Git, captura y migración

Se necesita Git en PATH. Se admiten ramas sin commits, refs empaquetadas y worktrees con archivo `.git`. Cada worktree conserva su identidad independiente. Un HEAD separado usa un ámbito por hash de commit con el marcador reservado `@{HASH}`. Esos recuerdos solo entran automáticamente al recuperar el mismo commit en HEAD separado.

La captura asigna la rama desde el repositorio verificado y separa los lotes cuando cambia. Un lote antiguo no puede iniciar ni confirmar extracción en otra rama. Se descarta al reclamarlo si su rama ya no coincide. Un resultado en vuelo que cambie de rama falla sin guardar recuerdos. El observador consolida recuerdos de la misma rama y la deduplicación de contenido incluye ese ámbito. Los recuerdos compartidos siguen disponibles en la recuperación explícita y automática.

La memoria migra transaccionalmente de schema 4 a 5 mediante `branch` y `archived`, con un índice de ámbito y la tabla `memory_branches`. Esta conserva la generación de cada rama y evita reutilizar lotes anteriores a su eliminación, incluso cuando todavía no se había guardado ningún recuerdo. Los datos anteriores permanecen compartidos, con IDs, relaciones y FTS conservados. El contexto migra de versión 1 a 2. Se mantienen los controles de clientes, worker y mantenimiento durante la actualización. Los clientes antiguos deben cerrarse antes de migrar.

`tests/memory_branches.py` recorre CLI, MCP y hooks con Git real y sin inferencia. Rust comprueba la migración, su rollback, la extracción por rama y el rechazo de resultados de otra rama. Las pruebas anteriores de aislamiento, olvido y presupuestos continúan aplicándose.
