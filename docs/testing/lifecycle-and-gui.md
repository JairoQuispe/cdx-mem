# Validación de lifecycle y escritorio de 0.8.0

El candidato compilado desde `6c1177f` usa el ejecutable SHA-256
`6453b4a9a6a770c20351023d4fb3cee977a7a4b71de47485644d941f0e1f3229`.
Las evidencias locales de esta ejecución están en `target/gui-lifecycle/`.
No se modifican los informes históricos de otras versiones.

## Matriz nativa

Ejecutar una matriz cada vez, sin otros clientes de memoria activos. La detección
de procesos del ejecutable distribuido sigue siendo real y conservadora.
`--codex-exe` selecciona el ejecutable nativo de cada backend, sin cambiar PATH.

```powershell
py -3 -B tests/memory_lifecycle_e2e.py --artifacts target/gui-lifecycle/cli
py -3 -B tests/memory_lifecycle_e2e.py --codex-exe RUTA_AL_BACKEND_DE_ESCRITORIO --artifacts target/gui-lifecycle/backend
```

| Grupo | CLI 0.174.0 | Backend 0.180.0-alpha.5.1 |
|---|---|---|
| Actualización desde 0.5, rechazo con clientes antiguos y conservación de datos | Pasa | Pasa |
| Relay: UTF-8, stdin/stdout/stderr, argumentos y códigos de salida | Pasa | Pasa |
| Launchers concurrentes y runtime externo | Pasa | Pasa |
| Plugin deshabilitado y preflight sin Node | Pasa | Pasa |
| Rollback con fuente estable, sobrescrita y retirada | Pasa | Pasa |
| Actualización desde 0.7 con MCP y worker activos | Pasa | Pasa |
| Retirada asistida y datos conservados | Pasa | Pasa |
| Retirada nativa y salida por lease/inactividad | Pasa | Pasa |
| Purga confirmada por proyecto, aislamiento y reactivación | Pasa | Pasa |

Las dos matrices terminaron con nueve grupos aprobados cada una, limpieza
correcta, cero inferencias y sin copiar autenticación. Los resultados completos
están en `target/gui-lifecycle/cli/result.json` y
`target/gui-lifecycle/backend/result.json`.
El [resumen publicado](lifecycle-0.8.0.json) contiene los nueve resultados de cada
backend y las huellas de sus informes locales.

## Pruebas de GUI

**Validación manual terminada, con las rutas observadas descritas abajo.**
Pasaron lectura entre sesiones, índice inicial, checkpoint, corrección,
compactación, reinicio/reapertura y olvido. Ejecutar el backend como CLI no
acredita por sí solo la interfaz gráfica.
Computer Use rechazó el acceso a la aplicación con
`product policy blocks this app`; no se sustituye esa comprobación por llamadas
de chat ni por resultados de matrices nativas.

Se ha preparado un proyecto Git separado en
`target/gui-lifecycle/gui-project`, con captura y contexto habilitados y
observador deshabilitado. Sus datos de prueba son sintéticos. El estado y los
identificadores de las fixtures se conservan en
`target/gui-lifecycle/gui-state.json`; las instrucciones del primer paso están en
`target/gui-lifecycle/GUI-PASOS.txt`.

El candidato quedó instalado en el perfil de escritorio con datos conservados y
se restauró el worker habilitado. El usuario operó el compositor y reinició Codex;
se contrastaron capturas visibles, entregas de contexto, turnos nativos y procesos.
Las fixtures se olvidaron al terminar: cero recuerdos activos, cero cuerpos de
recuerdos y cero entradas FTS en el proyecto de prueba. El worker sigue habilitado.

Las dos primeras consultas se enviaron manualmente desde conversaciones nuevas
del proyecto. Ambas devolvieron el código esperado sin incluirlo en la pregunta.
Se comprobaron sesiones distintas, eventos `SessionStart`, `UserPromptSubmit` y
`Stop`, entrega automática de detalle de revisión 1 y ausencia de herramientas
en los turnos leídos mediante `read_thread`. Como el detalle sustituye al índice
en la misma clave, el índice se comprobó en otro turno dedicado, descrito abajo.
La evidencia local de estas dos consultas está en
`target/gui-lifecycle/gui-first-two-verified.json`.

La corrección devolvió la revisión 2. La compactación manual produjo
`PreCompact`, `PostCompact` y `SessionStart` con origen `compact`. El ledger
registró la revisión 2 en la época 2 antes de la pregunta posterior, que recibió
el valor vigente sin herramientas. Esto acredita la reinyección autónoma del
detalle; no demuestra que el resumen del modelo excluyera ese valor. Evidencia:
`target/gui-lifecycle/gui-correction-compaction-verified.json`.

El checkpoint creó un hallazgo nuevo `GUI-CHECKPOINT-fc708ac8`, con procedencia
de la conversación GUI y llamadas completadas a `memory_related`, `memory_search`
y `memory_save`. Conservó la decisión del código en revisión 2 y no creó
pendientes. El mensaje registrado contiene la referencia calificada
`$cdx-mem:memory-checkpoint`. Otros dos intentos, incluido uno desde un archivo
de texto plano en una conversación nueva, también llegaron calificados al hook.
Se valida la resolución de skills de la GUI; no se afirma que esta superficie
haya ejercitado el hook con el texto literal sin normalizar. La ruta literal
se comprobó aparte con `tests/memory_context_e2e.py` sobre el backend nativo
0.180.0-alpha.5.1 y proveedor local simulado: doce sesiones aprobadas, incluida
la comprobación de que el alias entrega la guía empaquetada. Evidencias:
`target/gui-lifecycle/gui-checkpoint-verified.json`,
`target/gui-lifecycle/gui-alias-native-verified.json` y
`target/gui-lifecycle/context-raw-alias-backend/result.json`.

Tras reiniciar Codex no quedó ningún PID compartido entre las dos familias de
procesos de escritorio observadas. La conversación reabierta emitió
`SessionStart` con `source=resume`, recibió el detalle de revisión 2 en la época 3
antes de la consulta y respondió con el valor vigente sin herramientas.

Otra conversación nueva respondió con los cuatro títulos del índice, ausentes
de la pregunta. Se comprobaron cuatro entregas `detail=0` anteriores al prompt,
cero coincidencias léxicas para esa consulta y cero herramientas del agente.
Evidencia de reapertura e índice:
`target/gui-lifecycle/gui-reopen-index-verified.json`.

El olvido vació las dos revisiones del código y retiró sus entradas FTS. Una
conversación nueva respondió `SIN_DATO`, sin herramientas ni entrega posterior
de esos recuerdos. Se siguieron pudiendo entregar otras fixtures, sin el código;
esto no se interpreta como reaparición del recuerdo olvidado. Después se
olvidaron los tres hallazgos sintéticos restantes. Evidencias:
`target/gui-lifecycle/gui-forget-verified.json` y
`target/gui-lifecycle/cleanup.json`.

Los casos comprobados y su criterio de aceptación son:

1. Una consulta desde el compositor de una conversación nueva recibe el código
   de la fixture sin que el usuario lo incluya en la pregunta y sin herramientas
   del agente. Contrastar `SessionStart`, `UserPromptSubmit`, `Stop` y el detalle
   correspondiente en `context_deliveries` del mismo proyecto y sesión.
2. Una segunda conversación del proyecto recupera el mismo dato, con sesiones
   distintas. Verificar también el índice de inicio.
3. La invocación de checkpoint desde el compositor guarda un hallazgo sintético
   por MCP y conserva la procedencia. Registrar la referencia que realmente
   entrega la GUI; distinguirla de la ruta literal del hook probada en CLI.
4. Una corrección desde otro proceso se entrega como una revisión nueva; no se
   responde con la anterior.
5. La compactación desde la interfaz revalida el detalle seleccionado. Exigir
   eventos de compactación y una entrega de la revisión vigente en la época nueva;
   una consulta léxica posterior por sí sola no prueba reinyección autónoma.
6. Reabrir la conversación o la aplicación conserva el acceso mediante una
   conexión nueva al runtime candidato.
7. Olvidar la fixture impide entregas nuevas. Comprobar una conversación nueva,
   porque el olvido no borra texto ya recibido por conversaciones anteriores.

Conservar solo evidencias visibles y metadatos de las sesiones de prueba.
No leer razonamiento privado ni presentar el estado `completed` de un hook como
prueba suficiente de captura durable. Al terminar, olvidar los recuerdos de la
fixture y restaurar la actividad normal del worker. No purgar otros proyectos.

Estas pruebas son funcionales. No establecen percentiles de latencia, ahorro,
facturación ni calidad semántica. La respuesta tras compactación también pudo
beneficiarse del resumen del modelo; la prueba de reinyección se apoya en la
entrega de contexto anterior a la pregunta.
