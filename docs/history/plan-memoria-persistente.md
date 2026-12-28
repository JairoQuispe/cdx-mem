# Plan de memoria persistente para Codex

**Versión local 0.6.0 DA en Windows.** La fase 7 conserva su cierre acotado. El suplemento de hooks mide el p95 de 20 intentos por categoría en una instancia de escritorio ya arrancada. La latencia cumple 750 ms. Se observaron fallos de captura que siguen pendientes de diagnóstico.

## Seguimiento de ejecución

La fase 1 comprobó memoria explícita entre conversaciones; la fase 2 añadió captura y preparación durable. La fase 3 completa el acceso MCP progresivo, con línea temporal, filtros, detalle seleccionado, protocolo acotado y medida del catálogo real. La extracción automática y la reinyección contextual conservan sus fases y pruebas propias.

| Fase | Estado actual | Evidencia y pendiente |
|---|---|---|
| 0 — Línea base y contratos | Completada para comenzar el hito manual | [Informe](fase0-memoria.md), snapshot de 93 archivos con hashes, [contratos y corpus](../README.md), capacidades verificadas y límites explícitos. Context Mode 2.2.25 se utilizó mediante MCP con Node actualizado 26.15.1 y quedó registrado solo en este proyecto. |
| 1 — Núcleo persistente | Completada para el hito manual | `src/memory/`, CLI `cdx-mem`, SQLite separada, FTS5, procedencia, versiones, ámbitos y olvido. Pruebas entre procesos y conversaciones nuevas de Codex aprobadas; [informe](fase1-memoria.md). |
| 2 — Captura y worker | Completada y revisada para Codex CLI Windows | [Informe y reproducción](fase2-memoria.md): 28 eventos/4 lotes en dos sesiones con subagentes, concurrencia y muerte de Codex antes de Stop, crash del worker después del claim, retención y opt-out. Lotes `awaiting_provider`, sin inferencia. |
| 3 — MCP | Completada y revisada para Codex CLI Windows | Siete públicas, `capture_event` solo aplicación, filtros, timeline ancla/intervalo/cursor, detalle conjunto atómico, handshake y presupuestos. Cuatro hilos reales con proveedor simulado, Code Mode MCP y coste fijo medido. [Informe](fase3-memoria.md). |
| 4 — Observador | Completada y revisada para Codex CLI Windows | [Informe](fase4-memoria.md), [validación](phase4-validation.json): SQLite v3, ledger durable, `thread/sample` aislado, 147 pruebas Rust/formato/Clippy, ocho grupos nativos y regresiones aprobados. Una inferencia real generó decisión y solución con citas exactas; 1.309 tokens de entrada/646 de salida reportados. Opt-in desactivado por defecto. |
| 5 — Recuerdo automático | Hito léxico completado y revisado para CLI Windows | [Informe](fase5-memoria.md), [validación](phase5-validation.json): 172 Rust, A→B, compactación, reapertura con revisión nueva y Code Mode verificados. Corpus: recall macro 96,15 % / precisión 100 %; paráfrasis independientes 0/10, sin afirmar recuperación semántica. PoC vectorial medido y no promovido por selección/calidad/coste. |
| 6 — Paquete | Completada y revisada para distribución CLI/escritorio | 183 Rust, formato/Clippy y nueve grupos por backend. App real: ciclo de instalación, persistencia A→B, hooks revisados/reinicio confirmados, índice de inicio ciego sin herramientas y detalle observado en la entrada real con evento/ledger coincidentes. Fixtures olvidadas; paquete de once archivos intacto. Detalle no ciego y compactación UI sin ejecutar, declarados. [Informe](fase6-memoria.md), [validación](phase6-validation.json). |
| 7 — Evaluación | Completada y revisada para 0.6.0 DA local | [Cierre inicial](fase7-memoria.md#cierre-local-de-fase7) con 206 pruebas Rust y nueve grupos por interfaz. Actualización, inyección inicial, [compactación manual](fase7-memoria.md#reinyección-tras-compactación-manual-en-escritorio) y [cuatro compactaciones automáticas](fase7-memoria.md#compactación-automática-y-latencia-en-escritorio) verificadas. Se mantienen los límites de calidad y coste de DA36, los dos suplementos fallidos y la ausencia de ahorro acreditado. |

Se delegaron almacén, worker y pruebas a tres subagentes con archivos separados. Context Mode se utilizó por MCP para indexar y buscar el código; mantiene registro local al proyecto con Node 26.15.1. Se supervisó el mismo chat de revisión `01a2b1f6-ac7f-7933-94d8-112411c0397e`: tras el hito manual, detectó un cruce de retención entre fuentes y snapshots que se corrigió y probó, incluidos datos v2 anteriores. El [cierre final](phase2-review.json) contrastó código, hash e informes sin hallazgos materiales pendientes. Un informe de revisión no sustituye evidencia de ejecución.

En fase 3 se volvieron a delegar SQL/modelos, MCP y suites a tres subagentes. El hilo del proyecto **«cdx-mem — revisión fases 1–3»** recibió criterios, código e informes y se supervisó hasta detectar y cerrar un P2 adicional: save/update consultaban después del commit. Se corrigió el ACK transaccional también para replays, con ocho escenarios deterministas y 99 pruebas aprobadas. Context Mode se utilizó para MCP, acceso y ACK. El [cierre de revisión](phase3-review.json) contrastó el SHA final y los diez informes, sin hallazgos materiales pendientes; la pertenencia del hilo al proyecto se verificó en la aplicación.

En fase 4 se delegaron persistencia, proveedor/aislamiento y corpus a tres subagentes. Context Mode 2.2.25 se utilizó por MCP con Node 26.15.1, también sobre las correcciones finales. Se supervisó el mismo chat del proyecto, ahora **«cdx-mem — revisión fases 1–4»**: detectó dos P2 (colisión al consolidar e inversión de negación en el título), ambos corregidos con regresiones y confirmados por inspección. El binario final `7654f0f7…` pasó ocho grupos, nueve suites de regresión y una extracción real con un despacho. La [validación](phase4-validation.json) conserva fallos previos y límites; la [revisión independiente](phase4-review.json) cerró sin hallazgos materiales pendientes después de contrastar el SHA y la evidencia final.

En fase 5 se delegaron recuperación, entrega/épocas y pruebas a tres subagentes. Context Mode se usó por MCP sobre fuentes finales y el chat de revisión detectó tres P2 corregidos. El [hito léxico](fase5-memoria.md) conserva pruebas nativas, límites y el resultado negativo de paráfrasis; el [PoC semántico](phase5-semantic-decision.json) no se incorpora al producto. La [revisión final](phase5-review.json) cerró sin hallazgos materiales pendientes para ese alcance.

Antes de modificar fase 2 se verificó otro snapshot de 121 archivos: `target/memory-baseline/phase1-20261226T112705Z`, inventario SHA-256 `7b8edf4bdfd11ae125262aca1b0d6132b3eea55550d31f7b7e9ec5d28e6d6ee8`. Se conservan la línea base original y los informes de fase 1.

Antes de fase 3 se verificó `target/memory-baseline/phase2-20261226T133717Z`: 141 archivos, inventario SHA-256 `c727228239438b55cbfec48ecd45dd95c8755964bbe36450f3d433b8a6191259`. Los informes de fases 1 y 2 conservan sus hashes históricos.

Decisiones comprobadas que precisan el diseño original: Windows usa volumen + `FILE_ID_128`, sin colapsar directorios sensibles a mayúsculas; el paquete legacy obtiene el proyecto del host mediante `codex/sandbox-state`, porque la CLI 0.174 no expande `${PLUGIN_ROOT}` en el comando MCP. La ruta de datos alternativa es estable bajo `$CODEX_HOME/memory/cdx-mem/`. Las pruebas y el [informe](fase1-memoria.md) documentan estos cambios y sus límites.

En fase 7, `strict-v6` y el primer sondeo MCP quedan como checkpoints históricos. La ruta Rust `hook_event` está implementada y probada en D/D2 después del respaldo C17 de 233 archivos; esos candidatos no se han promovido al perfil real. La procedencia del CLI queda asociada al tarball oficial y al tag, con los límites del informe. El preflight y la revisión resolvieron P1 para el origen configurado previo a WorkspaceRouting, sin acreditar cuenta, host final ni TLS. La latencia queda acreditada en los ámbitos nativos medidos; R1/R2 cerraron por separado 6/36 con cinco válidas cada uno y queda pendiente una comparación completa tras corregir perfil, congelar nuevo binario y renovar gates/proof; 13 permanece histórico. [Checkpoints y límites](fase7-memoria.md#checkpoints-de-mcp-evaluador-y-procedencia).

El [checkpoint E](fase7-memoria.md#checkpoint-e-guarda-temprana-del-worker) congela core `7229312c…`, once archivos e inventario `493817637022f0faaeff89e603d028517f11f63e8756b814d45e4b09388d9ff9`, con 36 fuentes. Solo cambia `worker.rs` frente a D2: adelanta la guarda de autoensure y conserva autorización antes de spawn. Formato, Clippy estricto, once unitarias de worker y build pasan; no se atribuye suite completa. HOT E pasa 20/20 funcionales, p50/p95/máximo 93,5/121/123 ms, pero falla 100 ms. El diagnóstico previo de veinte muestras registró p95 open/ingest/ensure de 2,115/44,032/15,625 ms y descartó la caché como optimización principal; su driver falló por tabla `context_deliveries` ausente y la prueba negativa posterior sigue UNKNOWN. Se conservan fallo y límites.

La [variante de tamaño](fase7-memoria.md#candidata-de-tamaño-13eaf194-captura-caliente-cli-y-backend) usa exactamente las fuentes E con opt-level z/ThinLTO/una unidad. Build PASS, core `13eaf194…`, once archivos e inventario `905f9ebf1e7dd307e106b5c5df97a0a02e2f4c5f943744cbc958605bf5ee2b12`: 3.489.792 frente a 5.400.576 bytes, 35,381 % menos. Es la candidata de validación y el release workspace por copia verificada. HOT CLI pasa 20/20 funcionales y p95 100 ms exactos, p50 72,5/máximo 105 ms; primera 66 ms incluida, sin margen. HOT backend 0.180 pasa sus propias 20/20 con p50/p95/máximo 74,5/93/98 ms, primera 70 ms incluida. Cada lote tiene 21 HTTP y cero inferencias, veinte IDs/24 eventos, worker deshabilitado y auditoría OS limpia. No se combinan muestras ni se acredita estabilidad, causalidad, poblado, GUI o suite completa. El rebuild en otro target-dir produjo `55afedff…`, preservado y distinto del 13 seleccionado: reproducibilidad entre target-dirs no acreditada. Rust completo usará size-z-build y los tres overrides; lifecycle, el paquete congelado 13, ambos pendientes. El smoke final 13 schema 2 pasó, sin ejecutar las 36 cadenas reales. El usuario sigue en `1a796977…`, sin promoción; se mantienen 750 ms para inicio/inyección y reinyección medida, y HOT 100 ms.

La [calificación fría vacía CLI del paquete 13](fase7-memoria.md#frío-vacío-cli-del-paquete-13) pasó veinte sesiones: handlers SessionStart/UserPromptSubmit p95 365/96 ms (máximos 444/105), cuatro ausencias de runtime verificadas 20/20, cero errores de hook, veinte HTTP y cero IA real. Stop p95 111 ms es diagnóstico; SessionEnd durable 20/20 conserva duración UNKNOWN y all-hooks=false. App→primera entrada p95 1.674,925 ms y MCP 642 ms son tiempos distintos y solapados, fuera del umbral del handler. OS verificó 42 identidades y runner ausentes, sin descendientes/nacimientos desconocidos/prefijos observables. Solo califica ese lote CLI vacío; no hereda otras superficies/condiciones.

El [frío vacío del backend 0.180](fase7-memoria.md#frío-vacío-del-backend-0180-del-paquete-13) pasó sus propias veinte sesiones: inicio/prompt p95 318/93 ms (máximos 334/96), Stop diagnóstico 118 ms (máximo 122), cuatro ausencias de runtime 20/20, veinte HTTP y cero IA. End durable 20/20 mantiene duración UNKNOWN/all-hooks=false. App→entrada 1.456,26 ms y MCP 570 ms son intervalos distintos/solapados, fuera del criterio de 750 ms del handler. OS verificó 42 identidades y runner ausentes, sin descendientes/nacimientos desconocidos/prefijos observables. No se combinan los percentiles CLI/backend ni se acredita poblado, reinyección, estabilidad o GUI.

El [poblado CLI de una memoria](fase7-memoria.md#frío-poblado-cli-con-una-memoria-del-paquete-13) pasó veinte perfiles: SS/UPS p95 258/91 ms (máximos 310/94), Stop diagnóstico 118 ms (máximo 131), seed por `McpClient.memory_save`, índice sin cuerpo y detalle ID/revisión 1/UTF-8 exactos con una entrega detail/época 1 en cada caso. Cuatro ausencias observadas 20/20, End durable 20 con duración UNKNOWN/all-hooks=false, veinte HTTP y cero IA. App→entrada 1.516,81 ms/MCP 631 ms van aparte y se solapan. OS 42 identidades + runner ausentes, sin descendientes/unknown/prefijo. Se registra la corrección explícita de publicación normal del harness SHA `80cd1dc6…`, sin descartar perfiles.

El [poblado del backend](fase7-memoria.md#frío-poblado-del-backend-0180-con-una-memoria) pasó otros veinte perfiles independientes: SS/UPS p95 257/92 ms, máximos 315/100; Stop diagnóstico 97/98 ms. Índice, detalle UTF-8 y ledger único, así como las cuatro ausencias, pasaron 20/20. Veinte HTTP y cero IA; End durable 20 con duración UNKNOWN/all-hooks=false. App→entrada 1.440,961 ms/MCP 576 ms son intervalos separados del handler y solapados. OS verificó 42 identidades + runner ausentes, sin descendientes/unknown/prefijo. Las dos fixtures de una memoria no acreditan escala, estabilidad, GUI ni reinyección y no se combinan sus p95.

El [smoke canónico schema 2 final 13](fase7-memoria.md#smoke-canónico-schema-2-del-paquete-final-13) pasó sin cambiar evaluador/proveedor/certificación: tres exec y tres HTTP con HOME dummy, cuatro capturas durables, comparaciones de configuración/proveedor y medidor 1/1 por caso, cero IA y sin leer/copiar autenticación real. Fuentes y once hashes del paquete fijados. Tras terminal natural 0, OS verificó ausentes seis identidades nativas y tres del launcher, worker deshabilitado/sin lock y cero descendientes/prefijos observables. Solo entonces se retaggeó cleanup=true, conservando proof original, acta y SHA antes/después con readback. Proof final SHA `b2db62ff954cbbe20d2e06df433e4c2c37536fb8b7cd804744dea9b629b3087c`; no sustituye las 36 cadenas reales ni cierra otros gates.

El [piloto de reinyección y la preparación de lifecycle](fase7-memoria.md#piloto-de-reinyección-y-preparación-de-la-ventana-final) mantienen sus límites: una secuencia funcional no califica p95; el reporte principal del piloto conserva false por retener 1 de 20 y 750 ms NOT_EVALUATED. Ese piloto sigue separado e inmutable. La fixture lifecycle `fae55fe2…` despacha MCP real y conserva fallback command; sintaxis/cinco checks puros PASS con Popen/run bloqueados, quince aserciones purge/stale ticket intactas, cero nativos/modelos. El coordinador revisó el diff; quedan revisión independiente y ventana final: se esperan 203 Rust nuevos, sin atribuirlos ni heredar C17; target absoluto size-z-build, perfil z/thin/1 y paquete congelado 13. El guard global permanece sin excepciones.

La [reinyección CLI con veinte perfiles](fase7-memoria.md#reinyección-cli-calificada-con-veinte-perfiles) ya terminó: 20/20 funcionales, veinte muestras por categoría y p95/máximo SS resume 194/356, SS compact 84/159, UPS resume 89/272 y UPS poscompact 82/88 ms, PASS de 750 ms por categoría. Cien HTTP y cero IA; veinte snapshots A rev1/ledger1, nonces legítimos únicos rev2, épocas 2→3, resúmenes sin nonce/dedup poscompact, bases íntegras/FK0, sin worker/lock/clientes. OS 62 identidades ausentes, sin descendientes/unknown/prefijo. End por archivo tiene veinte muestras p95 806/máximo 828 ms, diagnóstico separado; no reemplaza UNKNOWN por EOF ni implica PASS global.

La [reinyección backend 0.180](fase7-memoria.md#reinyección-del-backend-0180-calificada-por-separado) pasó sus veinte perfiles y valores por categoría: p95/máximo 207/247, 96/96, 82/89 y 107/107 ms, PASS de 750 ms. End archive 817/829 ms queda fuera del criterio. Cien HTTP, cero IA, veinte snapshots/bases íntegras/FK0 y veinte nonces rev2/épocas2→3/resúmenes sin nonce/dedup, sin worker/lock/clientes. OS 62 identidades ausentes y cero descendientes/unknown/prefijo; la primera lectura fallida por StartTime null se conserva y se corrigió sin repetir muestras nativas. No se combinan CLI/backend ni se acreditan escala, GUI o estabilidad universal.

La [calibración HOT preescrita](fase7-memoria.md#calibración-caliente-con-plan-previo-completada) terminó PASS: cuatro hilos/80 capturas por backend, p50/p95 posición76/máximo CLI 73,5/88/105 ms y backend 73/91/98 ms. T0 CLI100/105 se conserva; los cuatro hilos CLI tienen p95/máximo 100/105, 83/93, 88/90 y 82/82; backend 93/98, 78/88, 85/90 y 91/95. Seis runs nuevos, 126 HTTP, cero IA/exclusiones/reintentos; ambos grupos 4/4 funcionales y OS25 identidades ausentes, sin descendientes/unknown/prefijo. Plan y originales inmutables; coordinador recalculó los 80 por backend. No son 80 sesiones independientes ni garantía universal; no recalifica frío/GUI. QA funcional y sus cohortes OS terminaron; Rust/lifecycle finales y GUI permanecen pendientes.

El [LIVE R1 parcial terminal](fase7-memoria.md#live-parcial-terminal-y-deriva-de-certificación) terminó exit 1 con **6/36 y cinco válidas**. `06-02-solution-empty` fue bloqueada por deriva de perfil antes de A/B, con principal/observer 0; certificación 22,235 s y cadena 22,597 s. Se conserva el perfil aprobado 02/03/05 `1da19a84…` frente al rechazado `39a65974…`, sin relajar la guarda. Las cinco consumidas suman diez intentos principales y cinco observer, input 30.777, cached 16.384 incluido en input y output 2.634; evaluación 369,7 s y setup 8,402 s anidado. No hay ahorro acreditado. Resultado SHA `deaf6a67f3588c32cc553185ce524d61d3930f95018a352897c887906d434a1b`, manifest parcial de 75 archivos `1603852afaf0d122985b77c9b0c8c53b1cb79acbb0267359940efc098e996cbe` y OS LIVE PASS `d2c4d674a9e595e5df349af0909fa90e3b1932d276f1a49a713635206c86f722` quedan preservados.

Dos certificaciones posteriores a R1 con cero IA/diez HTTP locales reprodujeron `39a659…` con catálogos actuales idénticos, verificación SHA `fffec6e262933ae767b5ffecdb7f5777e8fb2eadced98dad02e4d92a519e17db`. El catálogo de `1da19…` de R1 no se conservó y su causa histórica concreta sigue sin probarse. R2 se ejecutó desde cero con debug/catálogos y proof frescos, sin importar esas cinco calidades. Paquete 13 y perfil de usuario `1a796977…` siguen sin promoción.

R2 fue una [cohorte independiente con snapshots](fase7-memoria.md#live-r2-terminal-snapshots-de-catálogo-y-cohortes-separadas), sin importar las cinco calidades anteriores: también terminó exit 1, **6/36 y cinco válidas**, en **353,757 s**, resultado SHA `9d5e707b5223c0ff934b016eb2665b81b212fd75bca4f8c72a8cbdfd68b54d68`. Evaluador `59d0604e…`, debug solo de certify, proof `4c37b0e8…` y core 13. Los snapshots 02/03/05 de perfil `1da19a84…` no tienen `.models[0].model_messages.async_compaction`; el rechazado 06 `39a65974…` contiene `{before_suffix, after_suffix}`. No se infiere actor ni equivalencia semántica general y se conserva la guarda. El sello R2 de 103 archivos SHA `2f20e8a6eaabf6245772aef3d2bbb0ec937f0a22f7a176d18d9be060c33a1775` queda aparte del manifest R1 de 75; Su contabilidad propia SHA `318324ed995bd3aef137ac13e2d3dc04fff6a18db7f63c09ce20a1bad95205f2` recoge diez intentos principales y cinco observer, input **30.827**, cached **16.384** incluido en input y output **2.670**, sin campos desconocidos; 06 tiene 0/0. Cuatro SQLite de trabajo dieron integridad/FK0 y worker parado sin owner; OS R2 PASS SHA `54e35705d322d59e69c969006b4c48825b29ad24f20bd54acad6396845a14081`: 23 identidades ausentes, cero descendientes/unknown/prefijos, locks libres y cinco leases muertos preservados. Verificación SHA `582fa55b61bb7af714b03b3d36d10b4312cd37692686b09acee3e24308ec6179`; sin matar procesos ni podar datos, y sin reconstruir intermediarios históricos expirados/separados. No hay ahorro ni mezcla de cohortes. El criterio 750 ms aceptado mantiene su ámbito medido; otras latencias siguen documentadas. Paquete 13 y usuario `1a796977…` no cambian.

La corrección de perfil revisada retira solo `async_compaction`, ignorado por el parser del CLI 0.174 fijado/verificado, del catálogo efectivo y del identificador de perfil; certify reutiliza el snapshot preparado sin segunda lectura de caché. Conserva guardas de imagen/perfil, sin lock global. **13 queda como candidato histórico medido**. El [build soportado de memoria](fase7-memoria.md#perfil-de-compilación-de-memoria) fija z/thin/1 con variables restauradas en `finally`, conserva `target/release`. Nuevo DA ya compilado/congelado, sin heredar métricas de 13 ni continuar R1/R2; usuario `1a796977…` sin promoción.

La [latencia nativa acotada DA](fase7-memoria.md#da-latencia-nativa-acotada-calificada) quedó calificada con evidencia propia: resumen SHA `c614a654a5ce896f3c379eb453a2e0f51f4663157e74a458f98db8de23094797`, plan `886f14ec…` y corrección de lector OS `dc1a1b08…`. SS/UPS p95 vacío CLI 280/95 y backend 300/93 ms; una memoria 263/90 y 276/92. Reinyección en cuatro categorías: CLI 175/99/83/78 y backend 195/90/89/80 ms, veinte por categoría/backend. HOT 80/cuatro hilos por backend: CLI p50/p95/máximo 76,5/92/98 y backend 78/94/100 ms; sin mezclar 160 ni usar datos del core 13. 14 runs terminales PASS, 448 HTTP locales y 0 IA, 128 SQLite íntegros/FK0,324 identidades OS ausentes sin descendientes/unknown/prefijos. Se conservan v1 de importación con 0 Native y 0 muestras y lector corregido sin repetir las primeras 20 muestras de V2. End archive p95/máximo 844/903 y 871/892 ms va aparte; EOF End UNKNOWN y arranque total separado/solapado. No hay750 global, escala, garantía universal ni GUI. Observer 8/8 y worker 16 mantienen sus actas propias.

La [cohorte real DA36 terminal](fase7-memoria.md#da36-terminal-ejecución-calidad-y-consumo), resultado SHA `48b41c5fa9851eca2678040d8da5e8ebb4339c7e88d271480c42e5e7f784c72e`, terminó naturalmente exit 0: 36/36 ejecutadas, 34 válidas y 0 fallos de runtime. Las dos inválidas built 23-correction y 27-forget tenían precondición false y ninguna memoria A seleccionable; siguen en denominadores ITT 12 y costes. B 27 `unknown` tiene score bruto true, pero no prueba olvido. Éxito calificado por none/empty/built: 1/12,1/12,5/12; fidelidad 12/12,12/12,10/12. Brecha de cobertura con modelo real para corrección/olvido, sin calificación automática ni calidad general acreditada. Fidelidad bruta segura 36/36; built 10/12 calificada pierde dos por precondición, no por alucinación. Construcción A built 5/12 con memoria y 7 fallos `invalid_evidence`, un intento/cero memorias; no se presenta 5/5 condicional como tasa ITT. Suplemento de entrega B SHA `c6ecd0a6…`:5 detalles locales B coinciden con las5 memorias automáticas A,0 en los otros7 incluidos 23/27; ledger/flush MCP desdecopias, sin prueba de cuerpo cloud. No alteraDA36 ni sus denominadores. Tiempo 2.575,597 s con setup 8,4 s anidado. Los 36 costes permanecen: input/cached⊂input/output none 57.317/47.104/4.076, empty 73.938/38.912/5.435 y built 93.186/38.912/15.429. 108 intentos: 24 principales por brazo y observer 0/12/24; uso completo, 0 reintentos lógicos/embeddings. No se suman caché ni reasoning, no se acredita ahorro ni factura/USD. R1/R2 mantienen costes/calidades separados. Calidad ITT independiente SHA `4e3048c4…` y assessment `a9f40cd2…` cerrados: ningún parche bloqueante demostrado por JSON ni umbral12/12 inventado; límites documentables para versión local con respaldo manual, sin afirmar fullauto/semántica/ahorro. Suplementos separados no reescriben DA36. Auditorías DA36 cerradas: costes `51ae6940…` con 224.441 input/124.928 cached⊂input/24.940 output y 108 intentos; OS `02b1f331…`, 106 referencias ausentes, cero descendientes/unknown/prefijos, 24 locks libres, worker deshabilitado y cero clientes. Adenda OS SHA `2d1d9192…` añade36 Native observer pagados desde metadatos WORK:142 referencias únicas ausentes y0desc/unknown/prefijos,24 locks libres; actas/resultados/costes anteriores y 589+684 archivos intactos. Sello `f7c278f2…` de 589+684 archivos intacto, acta final `4d445d35…` y readback `483ed122…` PASS, 36 fuentes y 11 archivos del paquete y metadatos preservados. 24 DB de trabajo íntegras/FK0, 24 certificados 1da/120 vínculos; no acceso SQLite original/sellado ni enumeración histórica exhaustiva. Los suplementos dc y sr posteriores se ejecutaron por separado y conservaron FAILED/unknown; fg no se ejecutó, sin reescribir DA36 ni sus denominadores; OS 324 de latencia y OS 44 de QA no se reutilizan. Release bloqueado: revisar cobertura y cerrar Rust/lifecycle nuevos, Update real y GUI; usuario sin promoción y fase 7 en curso.

Los [suplementos posteriores](fase7-memoria.md#suplementos-posteriores-operaciones-observadas-y-fallos-conservados) quedan separados de DA36. V4 dc, acta `859fe217…`, observó autoA decisión rev1→corrección manual rev2 activa/replaces→detalleB rev2 y respuesta29 minutos, FTS17=0/29=1; falló después en observer post-B unknown/needs_recovery30,156 s.4 intentos,1unknown, totalnull, límite inferior6.515 input/2.048 cached⊂input/766 output; sello69 yOS11 intactos, sin retry/recovery. Continuación sr/fg, acta `ee4e6fbf…`: solo sr conA/BWAL observados, post-Bunknown30,204 s; fg NO ejecutado.2principales+2observer,totalnull/subtotal6.554/4.096⊂input/827,OS11/1lock libre/sello75 intactos. Ambos FAILED, sin tres positivos, sin olvidar un recuerdo probado ni cambiar DA36. Probes de disposición largo/corto, acta `a3bb5ad5…`,0IA: P1exit 1 bootstrap_initialize_transport_unavailable, P2corto exit0/perfil1da/5HTTP; disposición observada, no causa MAX_PATH universal y sin entorno completo comparable. Root halló SAMPLE_TIMEOUT de 30 s en thread_sample.rs:54 delCLI 0.174 fijado; causa exacta delunknown no calificada, mcp investiga API antes de más inferencias. Sin cambios de código ni ejecución del wrapper/Update/GUI; fase abierta.

### Reinyección en escritorio · 27 de diciembre de 2026

**Aprobada en un caso de la aplicación de Windows.** El usuario ejecutó `/compact` en el chat de prueba después de que otro chat corrigiera el recuerdo. `PostCompact` cambió la época de 1 a 2. Al empezar el turno siguiente, `SessionStart(source=compact)` entregó una sola vez el detalle de la revisión 2 antes de `UserPromptSubmit`. El chat devolvió únicamente el valor nuevo sin herramientas. Se retiraron ambas versiones del almacén del plugin.

El [informe y la cronología](fase7-memoria.md#reinyección-tras-compactación-manual-en-escritorio) recogen los controles con Context Mode, la auditoría de los subagentes y el dictamen del chat de revisión. Pasaron las siete pruebas específicas de Rust. Con la app abierta pasaron 18 de 19 pruebas del módulo de contexto. La protección de clientes bloqueó la de purga, que había pasado en V3 con la app cerrada. La medición posterior de la app se recoge a continuación.

### Compactación automática y latencia en escritorio · 27 de diciembre de 2026

**Cuatro casos aprobados en dos chats de Windows.** Al superar el límite temporal de 3.000 tokens añadidos al contexto, la app compactó al empezar el siguiente turno. El plugin entregó una vez cada revisión vigente, primero la 2 y después la 3. En los dos controles no entregó detalles de un recuerdo conocido solo por su título ni de un recuerdo ya olvidado.

La consulta humana con compactación registró el nuevo contexto a los **11.070 ms** del inicio del turno, 53 ms antes de que se registrara la pregunta. El primer evento del modelo llegó a los 14.705 ms y el turno terminó a los **14.959 ms**. La consulta humana inicial sin compactación duró 3.689 ms. Las consultas eran distintas y estos tiempos incluyen trabajo de la app y del proveedor.

El [informe con los tiempos por caso](fase7-memoria.md#compactación-automática-y-latencia-en-escritorio) y la [matriz](phase7-validation.json) distinguen las mediciones de escritorio del p95 nativo de 750 ms. Se restauró la configuración del proyecto, se retiraron las tres revisiones de prueba y el observador quedó desactivado.

### P95 de los hooks en escritorio · 27 de diciembre de 2026

**Objetivo de latencia cumplido para los intentos medidos.** En una instancia real de escritorio ya arrancada, el host registró p95 de **357 ms en inicio, 108 ms en inyección y 126 ms en reinyección**, con 20 hilos por categoría. Se conservaron los intentos con fallos funcionales. No se modificó el producto por latencia.

La captura fue parcial. En la primera consulta hubo detalle en 18/20 casos. Tras compactar hubo reinyección autónoma en 17/20 y recuperación por la pregunta posterior en 3/20. En todo el ensayo y sus dos reintentos faltaron diez capturas durables. El [informe de medición](fase7-memoria.md#p95-de-los-hooks-en-la-instancia-de-escritorio) separa el cronómetro del host de estos resultados funcionales. La incidencia permanece abierta sin atribuirle una causa.

## Objetivo y resultado esperado

Convertir este proyecto en un plugin local de memoria persistente para Codex, tomando como referencia el ciclo de Claude-Mem: capturar actividad, extraer conocimiento útil, conservarlo entre sesiones y recuperar únicamente lo pertinente. Reutilizar Rust, SQLite, MCP, empaquetado y experiencia de medición del proyecto.

La primera versión completa debe funcionar en Windows nativo, con Codex CLI y la aplicación de escritorio. Debe recordar decisiones, soluciones, restricciones y tareas pendientes de un proyecto después de cerrar todos sus procesos y abrir una conversación nueva. Una memoria recuperada debe mostrar su origen y vigencia, y el usuario debe poder corregirla u olvidarla.

El éxito se mide por continuidad y calidad de las tareas, además del coste total.

## 1. Decisiones de arquitectura

- **Implementación en Rust.** Mantener un ejecutable local; incorporar módulos específicos de memoria en lugar de trasladar el runtime Bun/HTTP de la referencia.
- **Nueva identidad implementada: `cdx-mem`.** Mantener inicialmente el nombre del directorio del repositorio. `0.1.0` identifica el hito manual, `0.2.0` captura y preparación durable, `0.3.0` MCP progresivo y `0.4.0` extracción opcional. El ciclo automático completo requiere las puertas restantes.
- **Base `memory.sqlite3`.** Conserva recuerdos, eventos y trabajos mediante migraciones transaccionales.
- **Almacenamiento local como configuración inicial.** CLI: `--db`, `CDX_MEM_DB`, `PLUGIN_DATA/memory.sqlite3` y alternativa estable `$CODEX_HOME/memory/cdx-mem/memory.sqlite3`. El paquete vacía `PLUGIN_DATA` en sus propios hooks y MCP para compartir la alternativa o `CDX_MEM_DB`; el worker recibe esa misma base. No se adivinan rutas de caché.
- **Captura rápida y observador separado.** Los hooks guardan eventos admitidos y devuelven el control. La inferencia ocurre fuera del camino de ejecución de la herramienta.
- **Durabilidad de datos y trabajos.** Persistir eventos, lotes autocontenidos y estados. La recuperación de una caída debe distinguir trabajo seguro de retomar de una inferencia cuyo resultado o coste es desconocido.
- **Búsqueda progresiva.** Primero FTS5 y filtros; después búsqueda semántica si mejora una evaluación de recuperación. Los detalles se piden por MCP, con límites de salida.
- **Proveedor probado: `codex app-server` mediante `thread/sample`.** Se reutilizan modelo/proveedor y autenticación nativos; el aislamiento se certifica antes de activarlo. AGENTS global cargado pausa la inferencia. Mantener una interfaz de proveedor para que almacenamiento y búsqueda funcionen aunque el observador no esté disponible.
- **Distribución local de Codex.** Reutilizar el formato `.codex-plugin` y el marketplace existentes. La compatibilidad con otros sistemas operativos, publicación pública y sincronización entre equipos quedan como ampliaciones posteriores.

## 2. Componentes del producto

| Componente | Función |
|---|---|
| [Cargo.toml](../../Cargo.toml) | Ejecutable Rust con SQLite bundled, FTS5, serialización y CLI. |
| [CLI](../../src/main.rs) | Comandos de memoria, captura, contexto y administración del worker. |
| [MCP](../../src/mcp.rs) | Transporte JSON-RPC acotado y herramientas públicas de memoria. |
| [Almacenamiento](../../src/memory/store.rs) | Migraciones, transacciones, WAL, búsqueda y control de concurrencia. |
| [Eventos](../../src/memory/events.rs) | Normalización y filtrado de actividad visible. |
| [Worker](../../src/memory/worker.rs) | Preparación durable de lotes y ciclo de vida del proceso. |
| [Build](../../build.ps1), [paquete](../../plugins/cdx-mem/.codex-plugin/plugin.json) y [marketplace](../../.agents/plugins/marketplace.json) | Compilación, empaquetado y distribución local. |
| [Skill de gestión](../../plugins/cdx-mem/skills/memory-manage/SKILL.md) | Consulta, inspección y gestión de recuerdos. |
| [Pruebas](../../tests) | Proveedores locales simulados, medidores y comparación de sesiones. |

## 3. Arquitectura de destino

```mermaid
flowchart TD
    C[Codex CLI o escritorio] --> H[Hooks: normalizar y filtrar]
    H --> E[(SQLite: eventos y lotes)]
    E --> W[Worker local único por base]
    W --> O[Observador Codex aislado]
    O --> V[Validar recuerdos y procedencia]
    V --> M[(SQLite: memorias e índices)]
    C --> Q[MCP: buscar, consultar y gestionar]
    Q --> M
    M --> R[Selección con presupuesto y vigencia]
    R --> I[Contexto breve al iniciar o consultar]
    I --> C
```

Cada conversación puede abrir su conexión MCP stdio; las conexiones comparten la misma base. El worker tiene su propio ciclo de vida, bloqueo por base y apagado controlado. No depende de que una única conversación permanezca abierta. Mantener leases/heartbeat de clientes y un apagado tras 60 segundos sin clientes ni trabajo válido. La desinstalación asistida primero deshabilita nuevos arranques y detiene el worker, y después retira el plugin mediante la CLI. El retiro directo desde Codex puede requerir cerrar o reiniciar sesiones abiertas; no se presupone un hook de desinstalación. En Windows, iniciar procesos auxiliares sin ventanas visibles.

La captura y consulta deben seguir funcionando si el observador está pausado. Ante un fallo de memoria, la herramienta original de Codex conserva su ejecución y resultado; el problema queda visible en el estado del plugin.

### Contratos de datos propuestos

| Entidad | Información mínima |
|---|---|
| `projects` | Identidad estable, raíz canónica y política de worktrees. Separar copias independientes y evitar mezclar proyectos por nombre o remoto. |
| `sessions` / `agents` | Identificadores, proyecto, relación padre/subagente, fechas y época de contexto. Las sesiones del observador tienen un origen identificable y se excluyen. |
| `events` | Tipo, identificador de origen, orden, fecha, estado de ejecución y contenido admitido y acotado. Incluir fallos útiles, sin convertirlos en éxitos. |
| `batches` / `jobs` | Eventos de origen, petición y contexto suficientes, versión del extractor, presupuesto, caducidad, lease y estado de procesamiento. |
| `memories` | Tipo, título, texto, ámbito, fecha, archivos, estado y relación con la versión reemplazada. Tipos iniciales: decisión, restricción, solución, hallazgo y pendiente. |
| `memory_sources` | Relación con eventos, evidencia y rangos de origen disponibles. Conservar procedencia suficiente tras vencer la retención de eventos extensos. |
| Índices | FTS5; embeddings versionados por modelo si se incorpora recuperación semántica. Reconstrucción y borrado coordinados. |
| `retrievals` / `usage` | Memorias entregadas, presupuesto, latencia, consumo y proveedor. Diferenciar medición exacta, estimación y dato no disponible. |

Separar eventos temporales de recuerdos duraderos. Proponer inicialmente 24 horas de retención para contenido de eventos y un máximo de 5 minutos para trabajos pendientes de inferencia; validar estos valores en la fase 0. No conservar transcritos completos por defecto. Los recuerdos persisten hasta que se sustituyan, olviden o expire una política configurada.

Aplicar exclusiones configurables por proyecto/ruta y filtrado de credenciales antes de persistir o enviar contenido al observador. Solo procesar mensajes y resultados visibles; no capturar razonamiento privado. La memoria es evidencia contextual con procedencia, nunca una fuente de instrucciones con prioridad sobre el usuario.

### Durabilidad sin reproducción ciega

Estados propuestos: `pending`, `running`, `completed`, `paused_budget`, `needs_recovery`, `expired` y `failed`.

En fase 2 solo están implementados `pending`, `running`, `completed` y `expired` para **preparación local**, con lote `awaiting_provider` o `expired`. La preparación y su confirmación son atómicas y no tienen coste de proveedor. `paused_budget`, `needs_recovery` y `failed` pertenecen a la inferencia futura de fase 4; no se simulan ahora. Los lotes incompletos conservan `incomplete` y `gaps` explícitos.

- Deduplicar por identidad de proyecto/sesión/agente/evento; para llamadas de herramientas incluir `tool_use_id` y tipo de evento. Repetir una entrega no crea otro recuerdo.
- Reclamar trabajos con lease y guardar recuerdos más confirmación del lote en una transacción.
- Un lote es autocontenido: no reejecutar fragmentos que dependan de un estado conversacional del observador que ya desapareció.
- Una caída durante una inferencia puede dejar gasto y resultado desconocidos. Marcar `needs_recovery`; no prometer ejecución exactamente una vez ante el proveedor.
- Cuota, autenticación o presupuesto agotado pausan la inferencia. Un reinicio o renovación de cuota no dispara automáticamente el historial pendiente.
- Permitir recuperación explícita por rango y presupuesto, conservando huecos visibles cuando falte información. Expirar trabajos antiguos antes de enviarlos.

Esta cola durable es una decisión propia. El contrato actual de [ciclo de vida de Claude-Mem](https://github.com/thedotmack/claude-mem/blob/main/docs/architecture/observer-lifecycle.md) describe un observador vivo con cola en RAM y límites para evitar gasto tardío; no debe citarse como implementación de nuestra cola.

## 4. Integración con Codex

| Evento | Responsabilidad propuesta |
|---|---|
| `SessionStart` | Resolver ámbito, comprobar estado y entregar un índice breve. Usar un hook de comando que pueda leer SQLite aunque MCP todavía no esté listo. |
| `UserPromptSubmit` | Registrar la petición admitida y recuperar recuerdos relacionados con ella. |
| `PostToolUse` | Capturar resultados de herramientas locales soportadas, incluidas ediciones y errores. Excluir consultas del propio plugin. Evaluar MCP directo para reducir arranques de procesos. |
| `Stop` | Capturar la última respuesta visible del asistente (`last_assistant_message` cuando esté disponible), cerrar el lote y solicitar consolidación acotada; devolver el control sin esperar a la IA ni reiniciar el turno. |
| `PreCompact` | Persistir el checkpoint de captura disponible. |
| `PostCompact` | Marcar que la sesión necesita recuperar contexto; no intentar devolver `additionalContext` desde este evento. |
| `SubagentStart` / `SubagentStop` | Conservar atribución y relación con la sesión principal; capturar también la respuesta final visible del subagente. Evitar duplicar recuerdos comunes y separar los del observador. |
| `SessionEnd` | Registrar cierre y liberar recursos de sesión. El trabajo durable no depende de que siempre llegue este evento. |

La reinyección tras compactación se hará en el próximo evento compatible que se haya verificado, como `SessionStart` o `PostToolUse`. Invalidar la época de contexto al compactar y al iniciar, limpiar o reanudar una sesión; la deduplicación de entregas se limita a esa época. Si el host no entrega la respuesta final visible, registrar la limitación y evaluar una lectura acotada del transcrito mediante un adaptador probado. Mantener una matriz de cobertura de CLI, escritorio, herramientas directas, Code Mode, MCP y subagentes; los hooks no observan todos los caminos de herramientas alojadas.

Mantener hooks en una sola fuente por instalación para evitar ejecuciones duplicadas. El plan inicial usa hooks empaquetados y el mecanismo normal de revisión/confianza de Codex; no modificar silenciosamente hooks globales para evitar revisiones. Las capacidades y formatos de transcritos se detectan y prueban, no se asumen estables. Referencias: [hooks](https://learn.chatgpt.com/docs/hooks) y [empaquetado de plugins](https://developers.openai.com/plugins/build/plugins#bundled-mcp-servers-and-lifecycle-hooks).

### Observador con IA

Probar `codex app-server` en un espacio privado, con sesiones efímeras y herramientas, MCP, hooks, skills e instrucciones del repositorio desactivados. Verificar la configuración efectiva; si la versión instalada no permite comprobar el aislamiento, mantener el proveedor deshabilitado y mostrar el motivo.

La prevención de recursión requiere exclusión en origen y filtros de captura: no observar sesiones del observador, resultados de las herramientas de memoria ni bloques de contexto reinyectados. El observador recibe lotes acotados, produce JSON validado y no ejecuta acciones sobre el proyecto.

Comenzar con una sola inferencia concurrente, límites por lote y presupuestos de llamadas/tokens. Una respuesta inválida no se incorpora como recuerdo. Conservar los eventos admitidos mientras su retención lo permita y mostrar el estado del procesamiento. El proveedor de referencia puede usar la sesión de ChatGPT; ello consume recursos/cuota y debe medirse. Fuentes: [proveedor Codex](https://github.com/thedotmack/claude-mem/blob/main/docs/codex-provider.md) y [cliente](https://github.com/thedotmack/claude-mem/blob/main/src/services/worker/CodexAppServerClient.ts).

## 5. Consulta y gestión de memoria

Herramientas públicas propuestas, con esquemas pequeños y respuestas limitadas:

- `memory_search`: índice de coincidencias con ID, título, fecha, origen y extracto breve; filtros por tipo, archivo y fecha.
- `memory_timeline`: contexto cercano a una memoria o intervalo, siempre dentro del ámbito autorizado.
- `memory_get`: detalle de IDs seleccionados, con procedencia y estado.
- `memory_save`: guardar explícitamente un recuerdo cuando la intención del usuario lo autorice.
- `memory_update`: corregir o reemplazar una memoria, conservando la relación de versiones.
- `memory_forget`: excluir inmediatamente un recuerdo de la recuperación y eliminar su contenido de eventos e índices asociados según su alcance.
- `memory_status`: cobertura, cola, disponibilidad del observador, límites y consumo.

Las herramientas usadas exclusivamente por hooks permanecen fuera del catálogo del modelo. El proyecto y los permisos se resuelven a partir del contexto de conexión/sesión verificado; un parámetro libre de búsqueda no autoriza a leer cualquier otro proyecto. La memoria global de preferencias será una opción explícita, separada de la memoria de proyecto.

La selección combinará relevancia léxica, archivos implicados, tipo, fecha y vigencia. No bastará seleccionar los últimos N recuerdos. Excluir recuerdos reemplazados u olvidados, deduplicar entregas por sesión y época de contexto y no rellenar el presupuesto con coincidencias débiles. Para hechos ligados a código, guardar referencias de versión y marcar cambios como posible obsolescencia; volver a verificar el código antes de tratar la memoria como verdad actual.

Presupuestos iniciales propuestos: 1.200 tokens para el índice de inicio, 600 adicionales por consulta automática del prompt y 2.500 para detalles de una llamada MCP. Son límites de diseño ajustables, no ahorros demostrados; registrar lo que realmente llega al modelo. La búsqueda semántica tendrá un adaptador y un índice versionado, con evaluación frente a FTS5 antes de habilitarla por defecto. Referencia: [búsqueda progresiva de Claude-Mem](https://github.com/thedotmack/claude-mem/blob/main/docs/public/architecture/search-architecture.mdx).

El olvido y la corrección deben invalidar cachés, FTS, vectores y trabajos pendientes para impedir que un evento antiguo regenere el recuerdo eliminado. Documentar el borrado lógico inmediato y la limpieza física de SQLite/WAL; desinstalar el plugin conserva datos salvo una orden explícita de purga.

## 6. Fases de implementación y puertas de salida

### Fase 0 — Línea base y contratos

**Entregas:** inventario recuperable del proyecto, contratos JSON de eventos/memorias, configuración inicial, matriz de compatibilidad y corpus de pruebas de recuerdos. Registrar versiones de Codex CLI/escritorio y el commit de Claude-Mem utilizado al implementar.

**Trabajo:** probar capacidades de hooks, `additionalContext`, atribución de subagentes, datos recibidos desde Code Mode, FTS5 y aislamiento de app-server. Fijar antes de medir los umbrales de calidad/latencia y los presupuestos del observador.

**Salida:** cada capacidad tiene evidencia o un límite documentado. Están definidos datos guardados, exclusiones, identidad de proyecto/worktree y comportamiento si no hay observador.

### Fase 1 — Núcleo persistente y memoria manual

**Entregas propuestas:** `src/memory/{model,store,scope}.rs`, migraciones independientes y comandos locales `save`, `search`, `get`, `update`, `forget`, `status`.

**Trabajo:** nueva base, FTS5, procedencia, versiones, aislamiento por proyecto, límites, retención e invalidación de trabajos asociados a borrados. Reutilizar las prácticas de transacción y concurrencia del almacén actual.

**Salida:** guardar una decisión, cerrar todos los procesos y recuperarla en un proceso nuevo; corregirla y olvidarla. Verificar que no aparece en otro proyecto y que la base antigua permanece utilizable como evidencia histórica.

### Fase 2 — Captura automática y worker durable

**Entregas implementadas:** `src/memory/{events,capture_runtime,capture_model,capture_store,worker}.rs`, migración v2, comando `hook` con JSON por stdin, administración `worker start/run/stop/status` e inspección `capture`. [Informe](fase2-memoria.md).

**Trabajo:** adaptar normalización de eventos, ampliar cobertura más allá de lecturas PowerShell, filtrar ruido, persistir lotes y ejecutar un worker por base. Resolver inicios concurrentes, cierre, locks, leases y estados tras caídas sin depender de archivos de bloqueo como única señal de vida.

**Salida:** dos conversaciones simultáneas no duplican eventos; matar procesos no corrompe datos; se recuperan trabajos seguros y se señalan los inciertos. Los hooks no bloquean las herramientas por indisponibilidad del observador. Medir latencia de captura sin inferencia.

La validación usa procesos reales y proveedor local simulado, conservando hooks y MCP instalados. Incluye dos sesiones con subagentes, muerte tras claim, leases, deduplicación, aislamiento, inactividad, retención, opt-out y latencias por componentes. La prueba adicional mata Codex antes de `Stop` y comprueba la recuperación automática por el mismo worker. Los números y hashes finales se conservan en los informes enlazados; la cobertura de escritorio y de edición nativa permanece pendiente.

### Fase 3 — MCP y acceso progresivo

**Entregas:** herramientas de memoria públicas, captura interna separada y pruebas de protocolo.

**Trabajo:** mantener `src/mcp.rs` y sus límites. Implementar búsqueda, línea temporal, detalle, guardado, corrección, olvido y estado. Vincular cada petición a su ámbito y acotar tanto entradas como resultados.

**Salida:** un agente de una sesión nueva recupera una decisión guardada en la anterior usando MCP. Verificar reinicialización, identificadores inexistentes, errores, concurrencia y denegación de acceso fuera del ámbito. Medir el coste fijo de los esquemas.

**Resultado de fase 3:** [evidencia consolidada](phase3-validation.json) y [sesiones progresivas](phase3-progressive.json), mismo SHA final `24ec144c…`. Se probaron controles vacío y de otro proyecto, cuatro hilos nuevos, selección de IDs y nonce ausente hasta pedir detalle; scopes A/B en una conexión, conflictos de escritura, olvido concurrente y recuperación de protocolo. [Coste](phase3-schema-cost.json) distingue catálogo nativo, representación real directa, tres herramientas genéricas y Code Mode. Los datos no acreditan facturación ni ahorro; Code Mode completó una búsqueda real sin reducir el catálogo propio en esta configuración.

### Fase 4 — Observador y extracción de recuerdos

**Entregas propuestas:** `src/memory/{observer,provider}.rs`, proveedor de prueba determinista y adaptador app-server.

**Trabajo:** lotes autocontenidos, salida estructurada, consolidación/deduplicación, procedencia, presupuestos, caducidad y pausas por cuota/autenticación. Comprobar aislamiento efectivo y cortar recursión. Diferenciar inferencia fallida, respuesta inválida y recuerdo descartado por falta de evidencia.

**Salida:** una sesión con una decisión y una solución genera recuerdos verificables, incluida una decisión expresada en la respuesta final sin llamadas a herramientas. Una sesión trivial no genera ruido. Cero eventos del propio observador se convierten en nuevos trabajos. Simular cuota agotada, caída durante inferencia y reinicio: ningún backlog dispara consumo sin control.

### Fase 5 — Recuerdo automático, relevancia y compactación

**Entregas propuestas:** `src/memory/{retrieval,context}.rs`, ranking FTS5, presupuestos y adaptador opcional de embeddings.

**Trabajo:** índice al inicio, búsqueda ligada a la petición, reinyección tras compactación y deduplicación por sesión/época de contexto. Resolver contradicciones y recuerdos desactualizados. Evaluar consultas semánticas/paráfrasis; incorporar vectores si el resultado justifica su coste.

**Salida:** una sesión B resuelve una continuación usando la memoria creada en A; lo repite después de compactación y reapertura. Probar también ausencia de recuerdos, coincidencias débiles, versiones reemplazadas y proyectos con nombres iguales. Verificar el texto efectivamente recibido por el modelo, incluidas rutas de Code Mode.

### Fase 6 — Transformación del paquete y experiencia de uso

**Entregas propuestas:** `plugins/cdx-mem/`, actualización de `build.ps1`, marketplace, README, comandos de diagnóstico y skills de consulta/gestión.

**Trabajo:** entregar hooks en una sola fuente y herramientas públicas de memoria. Probar instalación, actualización, revisión de hooks, reinicio y desinstalación conservando memoria. El ejecutable incorpora `worker stop` y una desinstalación asistida que deshabilita el servicio antes de retirar el paquete; documentar también el retiro directo y las sesiones abiertas. Probar actualización con worker activo en Windows: usar rutas de binarios versionadas y acordar la versión del protocolo/esquema, detener el worker antes de reemplazar su ejecutable o migrar la base y no ejecutar versiones incompatibles simultáneamente. Las skills explican el uso sin convertir todas las consultas en un flujo obligatorio largo.

**Salida:** instalación limpia en CLI y escritorio Windows, sin hooks duplicados ni dependencia de la antigua instalación. Actualizar conserva recuerdos; la desinstalación asistida detiene recursos y conserva datos. El retiro directo seguido del cierre de sesiones deja expirar los leases y apaga el worker dentro del límite documentado. La purga explícita elimina los datos del ámbito elegido.

### Fase 7 — Evaluación, ajustes y primera versión

Seguimiento de la evaluación actual: [informe de fase 7](fase7-memoria.md) y [matriz de validación](phase7-validation.json). Las pruebas y los candidatos no sustituyen el paquete activo hasta superar las puertas correspondientes.

**Entregas:** pruebas automatizadas, comparación de sesiones y reporte reproducible con consumo completo y limitaciones. La primera versión completa del ciclo automático requiere superar las puertas anteriores; `0.2.0` identifica captura y preparación local de desarrollo.

**Trabajo:** reutilizar harness de medición, adaptar `build.ps1 -Test` y preparar tareas de varias sesiones. Ejecutar pruebas de fiabilidad antes de las comparaciones con IA. Corregir recuperaciones perjudiciales, ruido y costes fijos antes de ampliar capacidades.

**Salida:** se cumple la matriz de aceptación siguiente y hay evidencia separada para CLI y escritorio. No publicar el plugin ni reemplazar una instalación activa únicamente porque las pruebas unitarias pasen.

Dependencia principal: **0 → 1 → 2 → 3 → 4 → 5 → 6 → 7**. Tras fijar los contratos, las pruebas, el protocolo MCP y el scaffold del paquete pueden avanzar en paralelo. La integración final exige completar el ciclo entero de captura, persistencia y recuerdo.

## 7. Validación y criterios de aceptación

| Área | Evidencia necesaria |
|---|---|
| Persistencia real | Recuerdo creado en A, procesos terminados, contexto de A ausente y recuperación correcta en B. Incluir reinicio del worker. |
| Fidelidad | Cada recuerdo automático apunta a evidencia admitida; no promover un fallo o una propuesta a resultado confirmado. Corpus con decisiones, soluciones y pendientes. |
| Ámbitos | Ninguna filtración entre proyectos, sesiones de observador y preferencias globales. Casos Windows de mayúsculas, enlaces y worktrees. |
| Recuperación | Corpus con al menos 30 consultas y relevancia etiquetada. Objetivos iniciales: recall@5 ≥ 80 % y precisión ≥ 80 % de lo inyectado; congelarlos en fase 0. |
| Vigencia y olvido | Lo corregido sustituye a lo anterior; lo olvidado no reaparece en FTS, vectores, contexto ni reprocesamiento. |
| Fiabilidad | Entregas duplicadas, eventos fuera de orden, dos sesiones, base ocupada, disco sin espacio, migración interrumpida, caída del worker y cuota agotada. Sin corrupción ni bloqueo del trabajo principal. |
| Cobertura | Eventos y contexto entregado comprobados en CLI/escritorio, herramientas directas, Code Mode y subagentes. Señalar vías no capturables. |
| Latencia | Criterio vigente elegido explícitamente por el usuario: inicio e inyección (SessionStart/UserPromptSubmit), y reinyección cuando esté medida, ≤ 750 ms p95 en frío. Medir y documentar las latencias de los demás hooks. Captura caliente conserva ≤ 100 ms p95. El criterio anterior aplicado a todos los handlers y sus incumplimientos quedan en el historial de fase 7, sin declarar aprobación global. La inferencia nunca forma parte de ese tiempo. |
| Coste total | Agente principal + observador + embeddings/reintentos. Registrar entrada en caché, sin caché, salida y tiempo; no sumar estimaciones locales como ahorro real. |
| Distribución | Instalación limpia, revisión de hooks, actualización y desinstalación con datos conservados. Probar apagado asistido y por inactividad tras retiro directo/cierre de sesiones. Sin procesos huérfanos o nuevas ventanas. |

Para el experimento de continuidad, preparar al menos 12 secuencias emparejadas de varias sesiones: sin plugin, con memoria vacía y con memoria ya construida. Mantener tareas, modelos y presupuestos comparables, alternar el orden y evitar contaminación entre variantes. Cada variante usa su propia base y copias del proyecto; B no recibe el historial de A. Evaluar resultado de la tarea de forma independiente y contabilizar también el coste de construir la memoria.

Los tests de Rust usan `cargo fmt --check`, `cargo clippy --locked --release --all-targets -- -D warnings` y `cargo test --release --locked`. `build.ps1 -Test` incorpora contratos MCP, migraciones, concurrencia, captura, worker y continuidad explícita. La evaluación futura añadirá entrega de contexto y medición completa.

Reutilización concreta del banco de pruebas:

Los nombres siguientes corresponden al prototipo del plan original. Solo `request_meter.py` conserva esa ruta en el árbol actual; las suites vigentes se describen en la [guía de pruebas](../../tests/README.md).

- `codex-e2e.py`: extraer el entorno Codex aislado y el proveedor simulado antes de cambiar nombres; otras suites lo importan.
- `mcp-concurrency.py`: adaptar arranque simultáneo, bloqueo de SQLite, duplicados y caída después del acuse.
- `observations.rs`: reutilizar patrones de migración e idempotencia con el esquema nuevo.
- `code_mode_phase6.py`: comprobar el contexto recibido realmente por el modelo en herramientas directas y anidadas.
- [request_meter.py](../../tests/request_meter.py) y `meter_e2e.py`: ampliar medición para sumar agente principal y observador, separando simulaciones de sesiones reales.

La comprobación en escritorio requiere evidencia de esa superficie; una ejecución CLI no la sustituye. Si una métrica de uso del proveedor no está disponible, marcarla como desconocida y evitar una afirmación de ahorro basada en datos incompletos.

## 8. Alcance de la primera entrega y ampliaciones

**Primera entrega completa:** memoria local automática por proyecto, eventos y trabajos durables, observador aislado, FTS5, MCP progresivo, índice al inicio, recuperación contextual, gestión de recuerdos, reinyección tras compactación, atribución de subagentes y validación CLI/escritorio Windows. Debe poder usarse también con recuerdos manuales cuando el proveedor esté pausado.

**Ampliaciones sujetas a evidencia:** búsqueda vectorial por defecto, panel visual, sincronización entre equipos, soporte de otros agentes, otros sistemas operativos y distribución pública. Se evalúan después del ciclo local completo, sin convertirlas en dependencias del almacenamiento ni del protocolo.

Las fases 0–4 cubren memoria explícita, captura, preparación durable, MCP progresivo y extracción opcional verificada. El hito de la **fase 5** entrega recuperación léxica e inyección automática. La semántica general no está acreditada; el siguiente hito del paquete es la fase 6. La transformación completa exige recuperación relevante y validación de las superficies previstas.

## Fuentes de referencia

- [Claude-Mem: ciclo general](https://github.com/thedotmack/claude-mem#how-it-works).
- [Manifest para Codex](https://github.com/thedotmack/claude-mem/blob/main/.codex-plugin/plugin.json) y [hooks específicos](https://github.com/thedotmack/claude-mem/blob/main/plugin/hooks/codex-hooks.json).
- [Ciclo de vida del observador](https://github.com/thedotmack/claude-mem/blob/main/docs/architecture/observer-lifecycle.md). Priorizar su contrato frente a descripciones anteriores divergentes de la cola en otros documentos.
- [Proveedor Codex](https://github.com/thedotmack/claude-mem/blob/main/docs/codex-provider.md) y [cliente app-server](https://github.com/thedotmack/claude-mem/blob/main/src/services/worker/CodexAppServerClient.ts).
- [Arquitectura de búsqueda](https://github.com/thedotmack/claude-mem/blob/main/docs/public/architecture/search-architecture.mdx).
- [Hooks de Codex](https://learn.chatgpt.com/docs/hooks), [MCP](https://learn.chatgpt.com/docs/extend/mcp) y [paquetes de plugins](https://developers.openai.com/plugins/build/plugins).

Estado actual: fg ya se ejecutó en su run separado y calificó1/1 (actaad10baee…); las frases fg no ejecutado describen solo V4 ycontinuaciónsr/fg previas. Agregado8838866d… mantiene dc/srFAILED y2unknown/totalnull. Fuente CLI0.174 thread/sample timeout fijo30s, DTO sin timeoutMs/maxOutputTokens/effortopcional, wirepagadono retenido; sin causaindividualprobada. Ventana final lanzada/esperando cierre completo de Codex; cero puertasfresh ejecutadas yUpdate todavíaNO. No marca fasecompleta.
