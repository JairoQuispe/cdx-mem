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

**Pendientes.** Ejecutar el backend como CLI no acredita la interfaz gráfica.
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
se restauró el worker habilitado. Son necesarias conversaciones nuevas y revisión
manual de hooks para cargar la generación nueva. La fixture sintética sigue
preparada; no se considera una prueba GUI ejecutada.

La comprobación manual debe cubrir:

1. Una consulta desde el compositor de una conversación nueva recibe el código
   de la fixture sin que el usuario lo incluya en la pregunta y sin herramientas
   del agente. Contrastar `SessionStart`, `UserPromptSubmit`, `Stop` y el detalle
   correspondiente en `context_deliveries` del mismo proyecto y sesión.
2. Una segunda conversación del proyecto recupera el mismo dato, con sesiones
   distintas. Verificar también el índice de inicio.
3. La invocación corta `$memory-checkpoint` guarda un hallazgo sintético por MCP
   y conserva la procedencia de la conversación.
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
