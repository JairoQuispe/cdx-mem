# Contrato de implementación de fase 4

Estado: contrato implementado. Las pruebas y su alcance constan en [fase4-validation.json](../history/phase4-validation.json).

## Responsabilidades

- SQL/modelos: `observer_model.rs`, `observer_store.rs`, migración v3 e invalidación dentro del CRUD existente.
- Proveedor: `provider.rs`, adaptador real de Codex app-server, aislamiento, supervisión del proceso y pruebas/probes propias.
- Runtime: `observer.rs`, validación de candidatos, política/configuración, integración no bloqueante con worker, CLI/MCP y documentación.
- E2E: worker y app-server reales con Responses local programado; aislamiento, fallos y prueba live acotada posterior.

## Activación y presupuestos

El observador es opt-in por proyecto en `.codex/memory.json`, junto a la política de captura. Con `observer.enabled=true` la extracción es automática; no exige aprobación por lote. El estado predeterminado permanece deshabilitado hasta configurar y acreditar el proveedor. Ninguna inferencia forma parte del hook.

El hook registra la política de observador en SQLite con fecha de servidor previa al ingest. La primera activación establece una época; solo se encolan lotes vigentes con algún evento significativo recibido desde esa época. Esto permite contexto anterior del mismo turno, sin procesar automáticamente un backlog anterior a la activación. Leer de nuevo el archivo no renueva la época ni limpia pausas.

La autorización interna del runtime selecciona IDs nuevos y reserva cupos durables por proyecto antes de despachar. Una inferencia concurrente como máximo por base. Límites iniciales: una llamada de modelo por lote, cuatro llamadas por hora/proyecto, 32 KiB de respuesta estructurada y cinco candidatos. El material de entrada y las fuentes conservan los límites y TTL de fase 2. Presupuestos de tokens de admisión se separan de uso real y de cualquier límite que la API no permita imponer.

La CLI instalada 0.174 no expone un límite duro de tokens de salida en `thread/sample`. Se aplican admisión, número de llamadas, timeout y tamaño de salida; se detienen nuevas llamadas si se excede el presupuesto o el uso queda desconocido. Se registra el uso reportado o `unknown`, sin afirmar un techo duro de facturación. Los reintentos HTTP/stream del proveedor están desactivados.

Cuota, autenticación, aislamiento y resultado incierto pausan el control persistente. Renovar cuota o reiniciar no reactiva backlog. `resume` explícito empieza una época nueva y presupuesto nuevo; `retry` exige IDs concretos, fuentes vigentes y presupuesto nuevo. Los trabajos antiguos no pasan a pendientes por esa reanudación general.

## Estados y atomicidad

La preparación de captura v2 sigue independiente. Schema v3 añade trabajos, intentos, autorizaciones, consumo y evidencia de observaciones. Estados de inferencia: `pending`, `running`, `completed`, `paused_budget`, `needs_recovery`, `expired`, `failed`, con motivo discriminante para cuota/auth/aislamiento/validación.

El claim reserva presupuesto y crea intento durable. Un callback `mark_dispatched` confirma el ledger inmediatamente antes de enviar `thread/sample`. `prepare` del proveedor solo inicializa/atestigua, sin inferencia. Una caída después de marcar dispatch queda `needs_recovery`, incluso si no puede probarse que llegó a enviarse. Nunca se reproduce automáticamente. Un intento reservado pero no despachado puede liberar reserva únicamente por estado probado.

El commit valida fuentes, vigencia, token y privacidad; escribe recuerdos, procedencia multievento, claves de deduplicación y ACK en una sola transacción. El recibo almacena IDs y contadores, no copias adicionales de cuerpos. Repetir ACK devuelve recibo y nunca vuelve a insertar. Corrección/olvido invalidan trabajos y fuentes relacionadas y conservan tombstones contra resurrección. Una sustitución cuyo contenido coincide con otro recuerdo activo se rechaza íntegramente. Para una afirmación con negación, título y texto deben ser idénticos y conservar un fragmento literal de la fuente; el validador léxico no acredita comprensión semántica general.

## Proveedor y aislamiento

Usar el Codex app-server instalado con el modelo/proveedor efectivos actuales, sin fallback ni sustitución. Entorno por whitelist, eliminando bindings heredados del chat principal. Auth se reutiliza desde su ubicación actual sin copiar credenciales ni modificar configuración global. La generación usa `thread/sample`, cuyo fork es efímero; su padre es un seed Legacy privado de metadatos y un turno estático propio, sin material del usuario. No se leen historiales ajenos. Instrucciones del proyecto/skills/hooks/plugins desactivados, MCP sin herramientas activas y catálogo de herramientas vacío antes de inferir.

`turn/start` queda descartado para generar observaciones: el test de herramienta desconocida demostró 109 solicitudes internas en un turno. `thread/sample` intercepta la primera generación antes de herramientas. Su API no admite `outputSchema`: se incluye el contrato JSON en el prompt y se valida localmente con límites y rechazo estricto. La certificación debe demostrar una petición de generación por muestra incluso ante una herramienta inesperada, salida `null` rechazada, uso reportado y ausencia de material del prompt/respuesta en el seed padre.

La condición efectiva es `instructionSources=[]`. Codex 0.174 carga instrucciones globales de `CODEX_HOME/AGENTS.md` por separado del límite de documentos del proyecto. Si informa fuentes globales, el proveedor rechaza la preparación antes de generar y pausa por aislamiento. La certificación debe probar ese rechazo con cero peticiones de modelo, y la exclusión de AGENTS de proyecto con un canario en el ancestro del CWD privado. El HOME auténtico debe superar por sí mismo la comprobación vacía; los HOME con credencial ficticia son exclusivos de pruebas. Este alcance no se amplía copiando autenticación ni modificando archivos globales.

Si es necesario, usar `model_catalog_json` privado con el mismo slug/proveedor y capacidades de herramientas eliminadas, aplicado al arranque. No confundir flags deseados con aislamiento efectivo: comprobar versión/configuración/modelo, instructionSources, estado MCP y request.tools real en las pruebas locales. Cualquier RPC de herramienta recibido se deniega, cancela e invalida el resultado. No persistir razonamiento ni leer transcritos.

El app-server y sus descendientes pertenecen a un Job Object Windows con kill-on-close, asignado al crear el hijo mediante `PROC_THREAD_ATTRIBUTE_JOB_LIST` en Windows 10 o posterior. El worker posee el handle y su muerte termina los hijos. El proceso se identifica por PID e instante de creación.

Desde 0.11.1, `observer enable` y `observer resume` comprueban el certificado contra el perfil efectivo antes de cambiar la política o la época. La preparación no envía `thread/sample`. El proveedor vuelve a verificar el aislamiento antes del despacho. El ejecutable debe ser un `codex.exe` de ruta absoluta. Se ignoran las entradas relativas o vacías de PATH.

El mínimo es **Codex CLI 0.174.0** según la precedencia de SemVer. Por ejemplo, `0.174.0-rc.1` queda por debajo del mínimo y `0.180.0-alpha.5.1` lo supera. El servidor inicial y el aislado deben anunciar la misma versión en `initialize`. Esa versión y la huella del ejecutable forman parte del perfil certificado. Un cambio de ejecutable requiere repetir `observer certify`, incluso si la nueva versión supera el mínimo.

## Salida y evidencia

JSON estricto versionado, con hasta cinco candidatos: tipo, título, texto, archivos, evidencia y reemplazo/consolidación opcional. La evidencia incluye IDs de eventos del lote y citas exactas presentes en material visible admitido; también puede referir al prompt contextual mediante su ID guardado. No se aceptan IDs ajenos, fuentes borradas/caducadas ni citas inventadas.

El texto puede ser un resumen fiel, conservando idioma, nombres técnicos, números, negación y grado de confirmación. No basta que exista cualquier cita: comprobar conexión del contenido propuesto con la evidencia. Rechazar entidades/números nuevos y cambios evidentes de estado; no promover propuestas, fallos o hechos inciertos a decisiones/soluciones confirmadas. La validación es conservadora y no promete demostrar semánticamente cualquier afirmación en lenguaje natural.

El observador clasifica y extrae conocimiento útil; una sesión trivial debe producir lista vacía. Deben pasar casos de decisión y solución con evidencia, decisión solo en respuesta final, resumen sin detalle espurio y contradicción texto/cita (por ejemplo cita SQLite y recuerdo PostgreSQL). Consolidación solo sobre recuerdos activos ofrecidos en el snapshot de contexto, con nueva evidencia y control de versiones; el modelo no decide el ámbito ni ejecuta herramientas.
