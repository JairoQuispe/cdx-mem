# Codebase Intelligence 0.10.0 · Fase 6

Este informe conserva la medición original de B5. El [seguimiento de las correcciones](codebase-intelligence-fixes-0.10.0.md) recoge las mediciones posteriores y el estado de publicación.

Evaluación completada en Windows. **B5 no está listo para publicar 0.10.0**: falla calidad de selección, latencia de hooks y latencia de contexto/impacto en ambas escalas. La suite funcional completa, actualización, purga, aislamiento, incrementalidad y reconstrucción pasan. Los fallos de metas se conservan en los resultados; no se convierten en aprobación.

| Criterio | Resultado final |
|---|---|
| Suite funcional, versiones y gestión | PASS; 285 Rust + 1 contador, integración completa y lifecycle 9/9 |
| Calidad reservada | FAIL; recall@10 0 % frente a ≥ 90 % |
| Negativas y rutas prohibidas | PASS; 0/5 negativas automáticas y cero rutas prohibidas |
| Contexto / impacto p95, 10k | FAIL; 565,147 / 239,505 ms frente a < 200 ms |
| Contexto / impacto p95, 100k | FAIL; 4.254,146 / 1.650,758 ms frente a < 200 ms |
| Hooks completos p95 | FAIL; 1.132 / 919 / 910 ms frente a ≤ 750 ms |
| Incremental y reconstrucción | PASS; 0/3 análisis y cuatro tablas iguales a índice limpio en ambas escalas |
| Presupuesto del corpus | PASS; 90 tokens completos y 380 bytes, con resultados vacíos |
| Control sintético de respuestas ricas | 2.560 tokens, excede el umbral diagnóstico de 2.000; 8.085 bytes, dentro de 64 KiB |

## Candidato y reproducción

- Runtime B5: `dfec4b58bfa04d70398397cd7eb9598992387f103b149d4563b4e585322887d6`.
- Versión 0.10.0; memoria 6, contexto 2, worker 2 y relay ABI 1.
- Evidencia local: `C:/PROGRAMACION/codebase-intelligence-evidence/phase6-0.10.0`.
- Manifiesto final de las 88 fuentes y entradas de prueba: `candidate-perf-5-harness-4.json`, SHA `dbc3080da8fea5df28de25874a7fbcb5548602b08dfd4ae29836570481431faa`. Los manifiestos anteriores conservan los estados de B3, B4 y los primeros arneses B5. Las comprobaciones finales de integridad se registran por separado.
- Se conservan los ensayos fallidos y los resultados anteriores. Las medidas de candidatos distintos no sustituyen las del B5.

El host de referencia es el Windows autorizado por el usuario. Las pruebas usan proyectos, bases y perfiles desechables. La actualización asistida y la purga requieren una ventana sin clientes antiguos; el usuario autorizó detener exclusivamente auxiliares de su usuario con la imagen verificada `be6d3c8091d38bd4a509427e1b31b0b1dd086a2d0d09ce3c3cee19a24cb38333` y el rol `serve --require-codex-project`. El runner verifica SID, imagen, argumentos y nacimiento de proceso mediante handle estable. No se acredita reconexión del host por la mera presencia de un proceso.

Referencia de hardware: Windows 10 Pro 10.0.19045, Intel Xeon E5-2670 v3 a 2,30 GHz, 24 procesadores lógicos y 31,90 GiB de RAM. Se secuencian las ventanas de compatibilidad y las mediciones de latencia.

Las pruebas de exposición de herramientas y del observador requieren metadata completa del modelo configurado. El primer entorno aislado omitía ese catálogo y detuvo `schema-cost` antes de ejecutar el caso. El runner preparado copia únicamente la entrada JSON exacta del catálogo seleccionado, con hash y procedencia, al perfil simulado; mantiene el proveedor local, proxies y ausencia de credenciales. No copia pesos, autenticación ni configuración real. El focal directo/Code Mode pasa bajo ese mismo entorno. La entrada y su copia conservan los mismos hashes al repetir CI, aunque el catálogo global del host se haya refrescado.

```powershell
pwsh -NoProfile -File ./build.ps1 -Test -BinaryPath ./target/release/cdx-mem.exe
py -3 -B tests/memory_codebase.py --suite quality --binary ./target/release/cdx-mem.exe --artifacts <carpeta-nueva>
py -3 -B tests/memory_codebase_hook_latency.py --binary ./target/release/cdx-mem.exe --samples 20 --artifacts <carpeta-nueva>
py -3 -B scripts/benchmarks/codebase.py --binary ./target/release/cdx-mem.exe --sizes 10000 100000 --artifacts <carpeta-nueva>
```

La suite rápida conserva la entrada `verify(binary, base)`, las 15 comprobaciones anteriores y cinco controles adicionales de CLI/MCP, hooks, incrementalidad y reconstrucción. `build.ps1 -Test` ejecuta la regresión incremental funcional con 64 archivos; la cualificación de escala se ejecuta aparte. El wrapper no sustituye las mediciones de calidad, escala o latencia nativa.

## Método de evaluación

El corpus reservado mantiene sus consultas, etiquetas, archivo de fuentes y manifiesto congelados. Se informa la media de cobertura de rutas imprescindibles entre las diez primeras para las 20 tareas positivas, por idioma, y las cinco negativas de contexto automático. Una salida vacía tiene cobertura cero; su precisión queda sin definir. La referencia 0.9 carece de `memory_code`, por lo que no se inventa una comparación de recall con esa capacidad.

Cada escala ejecuta 100 consultas distintas de contexto y 100 de impacto en un MCP persistente con índice listo. El ledger conserva argumentos, respuesta y duración de las respuestas recibidas, incluidos `isError` y estados inválidos; los timeouts o fallos de protocolo sin respuesta quedan en `failure.json`. El p95 usa el rango más próximo (`ceil(0,95 × N)`). El arranque del proceso y `initialize`, la actualización concurrente, la indexación inicial y la reconstrucción limpia se informan aparte. Windows mantiene el máximo Working Set; Private Bytes se muestrea cada 20 ms. Se mide cada proceso nativo de índice o MCP por separado, sin sumar Git, Python ni la memoria total del host.

La incrementalidad contrasta un árbol intacto y tres ediciones. Se cuentan por separado entradas enumeradas por Git, lecturas y análisis. La reconstrucción limpia compara rutas, símbolos, relaciones y FTS, sin usar tiempos como sustituto de exactitud. `enumerated_files` mide las entradas antes del filtrado; no equivale a `progress.total`.

Los tokens se cuentan con `examples/memory-token-counts.rs` y `o200k_base`. Se distingue `content.text` del resultado MCP completo, que también contiene `structuredContent` y el envoltorio. Los bytes corresponden al frame JSON-RPC completo. La meta de 2.000 tokens del plan corresponde al corpus reservado; el benchmark sintético aplica además ese mismo umbral como diagnóstico conservador y puede terminar con código 1 aunque sus comprobaciones funcionales y de latencia pasen. Son tamaños de representación, sin afirmar ahorro ni facturación. La medida de hooks usa 20 perfiles y sesiones nativas, con muestras de inicio, prompt y compactación; el arranque de la aplicación y las esperas del índice quedan separados del handler.

## Optimización durante la evaluación

El candidato inicial necesitaba varios procesos Git por consulta; el perfil de 160 archivos registró contexto p95 de 757,466 ms e impacto de 541,037 ms. B2 redujo impacto a 62,478 ms, pero contexto aún alcanzaba 210,221 ms y fallaba la meta de 200 ms.

B3 consulta metadatos Git locales acotados para el backend de archivos y conserva el fallback Git para reftable. Evita escrituras cuando no cambió el contexto de rama, los recuentos de símbolos innecesarios en consultas y la validación repetida de una ruta dentro de la misma petición. La consulta exacta usa índices y se filtra la evidencia léxica antes de validar archivos. Se mantienen la revalidación final de rutas, política, identidad, generación y rama, además de los guards de purga.

El ensayo `scale-b3-ready-01` reutiliza la base B2: contexto p95 de 140,066 ms e impacto de 68,509 ms. `semantic-equivalence-b2.json` confirma 200/200 respuestas iguales, incluido el resultado MCP completo, sin cambiar la selección.

El piloto completo independiente `scale-pilot-b3-01` registra contexto p95 de 141,693 ms e impacto de 67,916 ms. El caso intacto produce 0 lecturas/0 análisis y las tres ediciones, 3/3. La reconstrucción coincide en cuatro tablas: 160 rutas, 427 símbolos, 392 relaciones y 587 filas FTS. El resultado completo máximo es 2.102 tokens, con 1.032 en texto y 7.169 bytes: excede 2.000 en este diagnóstico sintético y explica su código de salida 1, sin atribuir ese fallo al corpus reservado. Durante la actualización concurrente hubo cuatro muestras por acción y contexto p95 de 280,762 ms, informado fuera de la meta de índice listo. El piloto no acredita por sí solo las escalas de 10k y 100k.

La suite completa B3 encontró una prueba frágil: `hook_ingest_commits_code_work_before_a_postcommit_writer_can_exhaust_the_budget` limitaba a dos segundos un reloj que también incluía 1.100 ms de espera inyectada. Se conserva el resultado rojo de 284/285. B4 sustituye exclusivamente esa última aserción de `cfg(test)` por la comprobación posterior al dispatch de `requested=true` y `request_seq=1`; mantiene el lector independiente previo, el presupuesto ya agotado y un único reconocimiento. La regresión focal pasa 1/1. El rebuild cambió el SHA, por lo que B4 necesita sus propias pruebas completas y mediciones. Este cambio no acredita ni relaja la meta de latencia real de los hooks.

`test-only-source-delta.json` confirma que revertir únicamente esa aserción reconstruye exactamente el hash de la fuente B3. La primera suite B4 pasó 285 pruebas Rust y una del ejemplo, pero falló al eliminar una base temporal: el helper compartido `semantic_snapshot` usaba el contexto transaccional de SQLite sin cerrar la conexión. Se añade cierre explícito a ese helper y a las conexiones del mismo patrón en las pruebas implicadas; las escrituras mantienen commit/rollback. Quick 15+5, impacto 33, contexto 36 y el self-check incremental pasan con limpieza temporal real. Estos cierres afectan a los arneses.

El control `scale-b4-ready-01` confirma 100 consultas por acción: contexto p95 de 145,160 ms e impacto de 64,436 ms, con arranque e inicialización separados de 676,307 ms. `semantic-equivalence-b3.json` acredita 200/200 respuestas completas iguales a B3. Los tokens del control sintético permanecen en 2.102 completos y 1.032 de texto, con 7.169 bytes. Este control de 160 archivos tampoco sustituye la medida de las dos escalas sobre B4.

## Supervivencia del worker en Windows

La suite B4 alcanzó `--abort-before-stop` y falló: el worker dejó de estar vivo al matar únicamente la CLI de prueba. La reproducción preservada `capture-abort-b4-diagnostic-01` mantiene PID, nacimiento y token en la fila, con `stop_requested=false`; la muerte ocurrió mucho antes del idle normal de 60 s. El control `capture-abort-fea3-control-01` usa el paquete fea3 histórico verificado y el mismo arnés byte a byte: reproduce la misma aserción, por lo que el síntoma no es exclusivo del perfilado B4.

El observador de solo lectura `upgrade-abort-win32-b4-01` mantuvo un handle estable: el worker pertenecía a algún Job y terminó con exit 0 unos 2,873 ms después de la CLI. Esos datos no identifican el Job concreto ni demuestran que el cierre fuese voluntario. La [fuente oficial de Codex 0.174](https://github.com/openai/codex/blob/2d42293d1d32079068f1e4ed8aa70fdbf146ec01/codex-rs/rmcp-client/src/stdio_server_launcher.rs#L488-L491) usa un Job sin breakaway para MCP; el [runner de comandos](https://github.com/openai/codex/blob/2d42293d1d32079068f1e4ed8aa70fdbf146ec01/codex-rs/hooks/src/engine/command_runner.rs#L284-L290) usa el [Job que permite solicitarlo](https://github.com/openai/codex/blob/2d42293d1d32079068f1e4ed8aa70fdbf146ec01/codex-rs/utils/pty/src/win/job.rs#L78-L95). El commit corresponde a la etiqueta oficial; no se atribuye un commit verificado al ejecutable local solo por su versión.

B5 cambia los cuatro hooks MCP al launcher de comandos ya usado por los otros cinco. El spawn común solicita `CREATE_BREAKAWAY_FROM_JOB` junto con `CREATE_NO_WINDOW`, conserva `inherit_handles(false)` y el NUL propio, y propaga el fallo si el host lo deniega. No se cambian las restricciones del Job de MCP ni se añade un broker o servicio. Los receptores MCP internos mantienen su compatibilidad.

`upgrade-abort-win32-b5-01` pasa el mismo caso con las aserciones originales: mismo PID y nacimiento antes y después de matar la CLI, lote preparado 9.713 ms después al vencer el lease, y parada posterior por la API de limpieza. `IsProcessInJob(NULL)` sigue siendo verdadero: la prueba acredita supervivencia a esa CLI, sin afirmar salida de todos los Jobs. El focal directo del worker pasa 16/16 con limpieza completa.

El negativo `upgrade-denied-worker-b5-01` usa exclusivamente procesos y un Job propios sin permiso de breakaway. El escape de control obtiene WinError 5; B5 conserva un evento, una sesión y una solicitud de código en cola, registra `worker_start_failed` y termina el hook con éxito sin actor ni lock. No hay fallback silencioso a un worker dependiente del caller. El Job queda sin procesos y no se termina ningún proceso ajeno.

Los antiguos ensayos 8/20 de RPC se etiquetan como diagnósticos del receptor interno; no cualifican la latencia de los hooks configurados. El arnés de 20 sesiones identifica el comando original y el waiter por identidad observable. El piloto B5 de una sesión registra 928/770/853 ms completos para inicio/prompt/reinyección: es funcional, pero no acredita el umbral de 750 ms ni el mínimo de muestras.

La primera suite B5 alcanzó el mantenimiento positivo del control incremental y encontró una expectativa anterior incorrecta: `worker start` ya devuelve `Conflict` durante mantenimiento, en vez de éxito con `running=false`. Se mantiene ese guard del runtime y se corrige la prueba para exigir el conflicto exacto, ningún worker ni lock y el control `(enabled=0, stop_requested=1)`. El focal B5 de 64 archivos pasa 40 checks, con mantenimiento y purga realmente ejecutados; ese tamaño acredita funcionalidad, sin sustituir el ensayo de escala.

El último grupo de lifecycle conservaba un setup anterior: intentaba instalar el lector 0.7/esquema 4 sobre la base principal ya migrada a 6. Se conserva el rechazo del lector antiguo y se mueve ese control a un perfil independiente: 0.7 crea su base 4 real y después actualiza a B5/6. Las aserciones de cliente vivo, rechazo, parada verificada y reemplazo permanecen intactas, y se comprueba que el principal sigue igual. El focal completo pasa 9/9 grupos, con limpieza obligatoria del subfixture y del principal. La retirada nativa observa la expiración real del cliente a 15,214 s y la salida del mismo worker a 75,711 s, sin override del idle.

## Actualización, purga y aislamiento

`upgrade-controlled-b5-04/upgrade/result.json` pasa sobre B5 con la referencia 0.9 `5dc9a0b3b03ef3742151b14fe098eee79081f69c22493aa6d6b3d57054e24ac2`. Instala el paquete anterior en un perfil temporal, conserva recuerdos, campos completos, fuentes, FTS y relaciones al migrar de 5 a 6 y abre conversaciones Codex distintas antes y después. Comprueba búsqueda, relaciones, reconstrucción contra un índice limpio, parada del worker y desinstalación conservando base y hechos de código. La purga positiva usa otro perfil desechable y conserva el proyecto vecino; elimina el trabajo antiguo y rechaza su actor. No hay inferencias reales, copia de autenticación ni cambios del perfil real.

`upgrade-controlled-b5-04/isolation/result.json` pasa sus seis grupos por CLI, MCP y hooks:

- Proyectos distintos con los mismos nombres y rutas relativas.
- Worktree con ámbito independiente.
- Cambio de rama con MCP abierto y trabajo anterior pendiente.
- Exclusiones modificadas después de indexar.
- Junction hacia un directorio externo.
- Purga positiva que conserva el vecino y elimina trabajos anteriores.

Ambos arneses terminan con `cleanup_passed=true`. Los intentos B3 anteriores no sustituyen esta evidencia: B3-01 abortó por una carrera de enumeración CIM; B3-02 conserva actualización y aislamiento aprobados, pero las pruebas Rust fallaron 284/285 y el registro del runner sufrió un bloqueo de archivo, por lo que no se inventa un exit del wrapper. El monitor corregido solo omite un proceso cuya desaparición confirma una segunda consulta y reintenta de forma acotada la publicación del audit. Un propietario desconocido vivo, una identidad incompatible, un error de registro persistente o un proceso de memoria de prueba pendiente de limpieza siguen impidiendo el pase de la ventana.

## Suite completa final

`upgrade-controlled-b5-04/full-suite-result.json` acredita `build.ps1 -Test -BinaryPath target/release/cdx-mem.exe`, exit 0 y SHA B5. Formato, Clippy, 285 pruebas Rust y una del contador pasan. También pasan protocolo, grafo, ramas, quick 15+5, impacto/contexto, E/S y paquete, worker, captura normal y muerte de CLI, compactación, admisión con tres retrasos, incremental 64 con 40 checks, fiabilidad, evaluación, progressive, coste de esquema, observador 8/8, corpus de recuperación, contexto nativo y lifecycle 9/9.

Los archivos de resultados finales tienen estos SHA:

| Artefacto bajo `upgrade-controlled-b5-04/` | SHA-256 |
|---|---|
| `full-suite-result.json` | `80e3edc9be1b9674e1fcdc257b820a25f302fdab966598455789714ea85b7696` |
| `upgrade/result.json` | `1fe10c02df8e12f8ada54dd48a6a65de7baf1dd379d4c7c674144ff3d67c8c68` |
| `isolation/result.json` | `042a2c0529fd674fd556652ced460d542a34c376472c1a0ee433ad8c330b0712` |
| `quiesce-audit.json` | `21d34400ffa1f701b4534f00925fc7a317c07831e16bdd4d59f68b2c5a0c1581` |

Los tres grupos del controlador terminan con exit 0, `passed=true` y ningún bloqueo del monitor. `tests_passed=true` se separa de `passed=false/state=awaiting_host_reconnection`: no se ha comprobado la reconexión del transporte real del host. No se crean procesos huérfanos para simularla. Las comprobaciones nativas anteriores corresponden a CLI/app-server con proveedor local simulado, sin validación visual de la GUI ni autenticación real.

## Calidad final del corpus reservado

`quality-b5-final-01/result.json`, SHA `f35a00fe5145e6e74c34f6f292b408a79dd9c190c6864eb53a6bb706084f5c02`, falla la meta real de calidad. El archivo de fuentes corresponde al commit `fe1148bbde580325e35d1c29aafd06bc56f037a4246aa0857b9418cdeaf964bf`, SHA `db81e5d89ca41b1487d7d0ab455fc75224091c4670fad178f898baeff7d88fd1`. El manifiesto reservado `d6ee9f6794b01a01fd0f3d786239902aaf8207618bd6bdb5e32ac749b5dca0d4` y los demás hashes son idénticos antes y después. No se ajustan consultas, etiquetas ni ranking con estos resultados.

| Medida | B5 | Meta / interpretación |
|---|---:|---|
| Tareas positivas con resultados | 0/20 | Todas las consultas explícitas quedan vacías |
| Recall@10 medio y micro | 0 % | ≥ 90 %; **FAIL** |
| Español / inglés | 0 % / 0 % | 10 positivas por idioma |
| Precisión macro y micro | NA | Sin predicciones; no se convierte en cero ni en éxito |
| Negativas con pistas automáticas | 0/5 | **PASS** |
| Rutas prohibidas explícitas / automáticas | 0 / 0 | **PASS** |
| Resultado MCP completo / texto | 90 / 35 tokens máx. | ≤ 2.000; PASS con salidas vacías |
| Frame MCP completo | 380 bytes máx. | ≤ 64 KiB; PASS |

El contador final es `b20a7b063aa1e82fd388f3c11aae0494cf0fb97d58fc5d03f74827cdd82669af`, `o200k_base`. Un resultado vacío cumple presupuesto sin demostrar recuperación útil. La ejecución real 0.9 completa su referencia, pero carece de `memory_code`: recall, precisión y delta quedan NA. La recuperación de recuerdos se prueba sobre una base vacía aislada y no representa una capacidad de navegación de código equivalente. No se ejecutan modelos reales.

Ambas modalidades reciben literalmente el mismo texto y la base no contiene recuerdos sembrados. La ruta automática añade candidatos exactos de identificadores o rutas embebidos; la explícita comienza por la coincidencia exacta del contexto completo. Diez positivas presentan alguna pista automática, pero esa presencia no mide acierto ni recall del 50 %: los límites y criterios de selección difieren. Los 25 resultados explícitos tienen estado `ready`; el cero no se atribuye a un índice pendiente.

El fallo afecta a la consulta explícita, por lo que la regla del plan para desactivar únicamente la selección automática no resuelve la entrega. La publicación de 0.10.0 permanece bloqueada.

## Latencia final de hooks nativos

`quality-hook-native-b5-final-01/result.json`, SHA `d4833db40dcf8fea18f34409f528df4903112ea729ae49635e70fa8449379d81`, conserva las 20 sesiones y sus tres handlers por sesión, sin descartar calentamientos ni outliers. Las 20 pasan las comprobaciones funcionales y su limpieza por API; el inventario final de memoria es cero. La meta de latencia **falla** en las tres clases.

| Handler original completo | N | p50 | p95 | Meta |
|---|---:|---:|---:|---:|
| `SessionStart(startup)` | 20 | 1.060 ms | 1.132 ms | ≤ 750 ms; FAIL |
| `UserPromptSubmit` | 20 | 874 ms | 919 ms | ≤ 750 ms; FAIL |
| `SessionStart(compact)` | 20 | 852,5 ms | 910 ms | ≤ 750 ms; FAIL |

Se cuenta la duración monotónica nativa del comando completo, incluidos PowerShell, Node y Rust. El p95 usa rango próximo, posición 19/20. La identidad se vincula 1:1 con `hooks/list`, evento, tipo, `displayOrder`, ruta fuente y comando revisado; el waiter de solo lectura queda separado. No se deduce el handler por menor duración ni se saca su bootstrap del presupuesto.

Cada fixture nativa contiene un recuerdo y tres archivos Rust, con base, índice y worker preparados. La aplicación/proceso es nuevo; la base no es fría y no se vacía el caché del sistema operativo. Esta medida no representa una primera indexación ni una carga arbitraria de repositorio.

Métricas separadas: inicio MCP p95 de 1.202 ms (20 muestras), waiters p95 de 2.119 ms (40) y aplicación fría hasta el proveedor p95 de 4.642,721 ms (20). No sustituyen el p95 del handler. El ejecutable Codex CLI medido tiene SHA `943ad74573ce3d54e8d052600ce1a43e2aeeba8b9622743915ec4505c94409c4`. Las peticiones van al proveedor local simulado; no acreditan GUI, autenticación real ni facturación.

`quality-b5-final-checklist-01.json`, SHA `64feb99debc32395f487f0cb0098950ff434adb6aed48182e2636d6a7221b89a`, cierra las 20 comprobaciones de integridad: corpus y 88 entradas intactos, binario y contador exactos, 25 respuestas explícitas listas, 60 duraciones y peticiones al proveedor simulado, los 20 clientes finalizados y los 20 workers detenidos por API. El inventario al entregar al benchmark contiene cero procesos de memoria.

## Escala final · 10.000 archivos

Primera escala de `scale-final-b5-01`, con B5 y el mismo contador que calidad. Preparación separada: generación 14,3751 s, verificación 81,5185 s y seed Git packed 11,8342 s. La indexación inicial termina lista en 145,4159 s, con 10.000 entradas enumeradas, 10.000 lecturas y 8.012 análisis.

| Acción lista, MCP persistente | N | p50 | p95 | Meta |
|---|---:|---:|---:|---:|
| Contexto | 100 | 437,839 ms | 565,147 ms | < 200 ms; FAIL |
| Impacto | 100 | 203,152 ms | 239,505 ms | < 200 ms; FAIL |

Arranque del proceso e `initialize`: 595,2065 ms, fuera de la muestra lista. Incremental sin cambios: 15,1807 s, enum/read/analysis de 10.000/0/0. Tres ediciones: 14,9488 s, 10.000/3/3. Reconstrucción limpia: 196,475 s, igualdad exacta en cuatro tablas con 10.000 archivos, 27.088 símbolos, 25.426 relaciones y 37.088 filas FTS. Las comprobaciones funcionales pasan.

El diagnóstico sintético cuenta 277 respuestas: máximo 1.261 tokens de texto, 2.560 del resultado completo y frame de 8.085 bytes. El límite de bytes pasa; el umbral sintético conservador de 2.000 tokens falla. No se traslada ese resultado al corpus reservado. Peak Working Set: 140.963.840 bytes en índice inicial y 140.668.928 en la reconstrucción; la base principal mide 77.283.328 bytes. El resto de recursos, actualización concurrente y hashes queda en los artefactos del ensayo.

## Escala final · 100.000 archivos

Preparación separada: generación 128,1987 s, verificación 882,2328 s y Git seed 121,4293 s. La indexación inicial termina lista en **1.467,2266 s (24 min 27,23 s)**; enum/read/analysis de 100.000/100.000/80.012. Arranque MCP e `initialize`: 68,0507 ms; primera petición lista separada: 3.180,3124 ms. No se suman a las 100 muestras por acción.

| Acción lista, MCP persistente | N | p50 | p95 | Meta |
|---|---:|---:|---:|---:|
| Contexto | 100 | 3.202,793 ms | 4.254,146 ms | < 200 ms; FAIL |
| Impacto | 100 | 1.556,927 ms | 1.650,758 ms | < 200 ms; FAIL |

Sin cambios: 124,4825 s, enum/read/analysis de 100.000/0/0. Tres ediciones: 140,7662 s, 100.000/3/3. El contador enumerado coincide con una invocación Git independiente en las cuatro pasadas; `progress.total=12` durante la publicación incremental no se presenta como número de archivos enumerados.

La reconstrucción limpia tarda **1.622,0221 s (27 min 2,02 s)** y coincide en cuatro tablas: 100.000 archivos, 271.888 símbolos, 255.831 relaciones y 371.888 filas FTS. No se repite ni se sustituye por una copia del caché incremental.

El diagnóstico de presupuesto incluye 899 respuestas en esta escala, sin descartar las concurrentes: máximo 1.261 tokens de texto, 2.560 del resultado completo y frame de 8.085 bytes. El límite de bytes pasa; el umbral sintético de tokens falla. El contador coincide con el usado en calidad.

## Actualización concurrente y recursos

Se ejecutan pares contexto/impacto durante toda la actualización, con intervalo configurado de 250 ms. Estas muestras se separan de las 100 consultas listas por acción:

| Escala | Muestras por acción | Contexto p95 / máximo | Impacto p95 / máximo | Estados observados |
|---|---:|---:|---:|---|
| 10k | 38 | 217,189 / 425,254 ms | 157,462 / 193,065 ms | queued, ready, updating |
| 100k | 349 | 108,882 / 4.362,267 ms | 82,478 / 1.855,242 ms | ready, updating |

Los percentiles concurrentes incluyen respuestas sin vista utilizable; no demuestran una consulta lista más rápida que la fila de latencia principal.

| Recurso nativo / estado tras cierre | 10k | 100k |
|---|---:|---:|
| Peak Working Set, índice inicial | 140.963.840 B | 1.299.075.072 B |
| Máximo Private Bytes muestreado, inicial | 142.385.152 B | 1.404.059.648 B |
| Peak Working Set, índice limpio | 140.668.928 B | 1.298.685.952 B |
| Máximo Private Bytes muestreado, limpio | 143.073.280 B | 1.404.579.840 B |
| Peak Working Set, MCP persistente | 15.306.752 B | 15.306.752 B |
| Base principal tras cierre | 77.283.328 B | 776.290.304 B |
| Base reconstruida tras cierre | 75.358.208 B | 756.559.872 B |

Private Bytes usa intervalo configurado de 20 ms, sujeto al planificador. El máximo Working Set lo mantiene Windows. Son procesos propios, sin sumar Git, Python ni memoria del host. Las medidas de base corresponden al estado tras cierre; no aparece WAL entonces y no se acredita un pico de espacio WAL durante la publicación.

`scale-final-b5-01/summary.json`, SHA `3a59ae16a31a4d3e246ecd36e55b28ff0ee5b5a9c7aba8cbcc25450135072cdb`, termina con `functional_passed=true`, metas de latencia/presupuesto sintético falsas y exit 1. Ambas escalas se ejecutaron completas. Duración total: 5.450,9839 s (90 min 50,98 s). Se preservan 277 + 899 respuestas. La limpieza desactiva ambos fixtures, cierra MCP y deja cero procesos propios. Un servidor be6 de la instalación real reapareció durante el último índice limpio; se registra como externo, sin detenerlo ni consultar su base o transporte.

## Checklists y decisión

- [x] Empaquetado y gestión: 0.10.0, memoria 6, compatibilidad de administración 3/4/5, contexto 2, worker 2 y relay ABI 1.
- [x] Subagente de actualización: actualización, purga, seis grupos de aislamiento y suite completa; clientes antiguos reales en perfiles temporales, cleanup verificado.
- [x] Subagente de calidad: corpus congelado, presupuesto completo, 20 sesiones nativas y auditoría de fuentes, clientes y workers.
- [x] Subagente de rendimiento: 10k y 100k completos, 100 consultas por acción, 0/3, enumeración/lecturas, reconstrucción independiente, recursos y ledger íntegro.
- [x] Documentación y checklist de Fase 6 actualizados, sin modificar las fases anteriores.

La evaluación se cierra con **publicación bloqueada**. Los siguientes objetivos de implementación son mejorar recuperación por tarea con datos de desarrollo separados del corpus reservado, reducir latencia de los comandos completos y corregir el crecimiento de coste en consultas/indexación antes de anunciar soporte de 100.000 archivos. No se cambia el umbral, el corpus o la definición de una muestra para aprobar el candidato. GUI, autenticación real, modelos reales y reconexión del transporte del host quedan sin acreditar.

La verificación de cierre de fuentes, binarios, resultados y prefijo inalterado del plan se conserva en `phase6-final-verification.json`, bajo la raíz de evidencia indicada arriba. La presencia del servidor externo no se interpreta como reconexión RPC verificada.
