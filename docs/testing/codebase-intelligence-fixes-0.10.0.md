# Corrección de los bloqueos de 0.10.0

**Candidato 0.10.0 aprobado en los criterios de entrega de Windows.** El producto medido en B22d y validado con la suite completa B22e conserva el 90 % de recuperación por idioma, elimina las dos rutas prohibidas y cumple los límites de latencia y tokens. B22f corrige únicamente la espera de una fixture IPC y pasa cinco ejecuciones focales consecutivas. Pasaron la actualización desde 0.9 y la purga en perfiles temporales. Este informe continúa la [evaluación B5](codebase-intelligence-0.10.0.md), cuyos fallos permanecen documentados. La [instalación real posterior y validación en Codex](host-installation-0.10.0.md) resuelven el pendiente de reconexión del chat. El candidato no se ha publicado.

La evidencia del ciclo está en `C:/PROGRAMACION/codebase-intelligence-evidence/phase6-fix-0.10.0`. Los pilotos de consultas B6 y B7 también conservan sus resultados en `C:/PROGRAMACION/codebase-intelligence-evidence/phase6-0.10.0/phase6-fix-benchmark-01`.

## Cambios y criterios

- La consulta explícita reconoce identificadores y rutas dentro de una frase. Una ancla exacta validada conserva referencias y asociaciones de memoria, evitando añadir hermanos por sus palabras genéricas.
- El selector utiliza 54 familias léxicas finitas en inglés y español, solo para código. Conserva términos de dominio como memoria, sesión, archivo y datos. La recuperación de recuerdos mantiene sus filtros. Se mantienen los umbrales de evidencia, los límites de candidatos y las validaciones de rutas.
- El formato léxico 3 conserva números, ceros iniciales, tokens alfanuméricos completos y términos de programación que el filtro de recuerdos descartaba. Los selectores numéricos acotan la búsqueda; las consultas, etiquetas y umbrales de los ensayos originales permanecen fijados.
- La migración reconstruye FTS desde metadatos publicados en lotes de hasta 256 documentos, con cursor durable y publicación final atómica. No fuerza un nuevo análisis Rust. La recuperación retira únicamente el binding del claim muerto después de comprobar que su propietario anterior ya no está vivo.
- Las consultas de referencias utilizan los índices existentes. La expansión por símbolos conserva sus ordinales, también cuando varias anclas comparten archivo; una consulta por archivo mantiene la expansión completa. Un caché incompleto exige reindexación; las consultas no crean tablas. Permanecen los controles de ticket, rama, política, huella y revalidación final del archivo.
- Las consultas del cliente MCP reutilizan su conexión y ticket originales, con el presupuesto de espera de tres segundos. Las regresiones verifican transacciones, alternancia de ámbitos y rechazo de un ticket obsoleto. El registro temporal de otro cliente queda fuera de la ruta de producción.
- `memory_code` entrega el JSON completo una sola vez en `content.text`. Las demás herramientas conservan su formato. El contador sigue midiendo todo el resultado MCP.
- Los hooks pueden reutilizar el worker por un canal privado de Windows autenticado con primitivas de la plataforma. Conservan la admisión durable y el ACK de stdout antes de confirmar contexto, sin reproducir por CLI un evento enviado. El ticket y el ownership se comprueban dentro de la transacción, también en rutas de omisión y suspensión.

Memoria permanece en esquema 6; contexto de hooks y protocolo del worker permanecen en 2; relay ABI 1. El formato léxico de código 3 es independiente de esos contratos.

## Evidencia de desarrollo

Los conjuntos públicos se declararon antes de implementar sus correcciones. No se abrieron consultas, etiquetas ni rutas privadas para desarrollar el ranking.

| Conjunto público | Antes | B9 | Negativas B9 |
|---|---:|---:|---:|
| Conceptos iniciales EN/ES | B6: 7/20 | 20/20 | 0/10 con resultados |
| Dominios generales, fixture original | B7: 7/24 | 22/24 | 0/12 con resultados |
| Dominios generales, fixture aislada v2 | B7: 8/24 | 24/24 | 0/12 con resultados |
| Selectores numéricos | B8: 7/13 | 13/13 | 0/6 con resultados y cero rutas prohibidas |

La fixture general original sigue fallando en dos casos: el filtro conservador interpreta `authorization::` como una asignación sensible y omite el símbolo, conservando la ruta del archivo. No se relajó ese filtro ni se sustituyó el resultado original. La copia pública v2 utiliza `rights.rs` para aislar el cambio de vocabulario y conserva sus propios hashes y comparaciones.

Los públicos B9 están sellados en `quality-context-01/b9-public-summary.json`, SHA `76fb5c87d391e6c3c516abd6c241d685c3b5d0f8226c4053e61373ad4ba9a10d`.

Los pilotos anteriores permanecen fallidos: B6 obtuvo recall reservado del 50 %, con dos rutas prohibidas explícitas; B7 todavía superaba 200 ms en contexto. Ninguno se presenta como candidato aprobado. El presupuesto sí pasó en B7: hasta 1.441 tokens completos y 4.700 bytes en ambas escalas, con 100 argumentos distintos por acción.

## Revalidación B10

Binario congelado: `138e75060f5afae532b1ac5fd0b92671beab6e2b177bb7a8163e3ea7a5ad31cd`. Este candidato sigue bloqueado.

| Comprobación | Resultado |
|---|---|
| Calidad reservada | Recall medio 50 %, identificadores 100 %, lenguaje natural 0 %, dos rutas no pertinentes. Cero pistas automáticas en las cinco negativas. Corpus y etiquetas sin cambios. |
| Consultas listas, 10k | Contexto p95 50,383 ms; impacto 28,922 ms. |
| Consultas listas, 100k | Contexto p95 243,361 ms, incumple 200 ms; impacto 115,107 ms. Cien consultas distintas por acción y escala, sin análisis de fuentes. |
| Presupuesto completo | Hasta 1.441 tokens y 4.700 bytes en escala; hasta 1.057 tokens y 4.366 bytes en calidad. Cumple ambos límites. |
| Canal local de hooks | Pruebas funcionales, integridad, autenticación, tickets y fallback aprobadas. Recuperación tras perder ACK: 0,694 ms, conservando una captura y cero entregas confirmadas. |
| Sesiones nativas | Quince completas, todas por encima de 750 ms. La sesión 16 falla durante compactación; el ensayo termina sin veinte muestras y no acredita p95. Se conserva el fallo y se amplía el diagnóstico del proveedor local antes de repetirlo. |
| Estático y regresión | Compilación, Clippy sin advertencias y regresión de cero commits transitorios aprobadas. La suite completa final sigue pendiente. |

Artefactos: `quality-controlled-b10-final-01`, `quality-b10-public-aggregate.json`, `b10-ready-ftsv2-01`, `hook-ipc-functional-b10-01` y `hook-native-b10-20-01`, bajo la raíz de evidencia de este ciclo. El agregado de calidad tiene SHA `bf9fba1b0d3cadd3eb56174e0e0d3ac6a728dce9d1b4848952cc54abbd9f1603`; el resumen de escala, `47e36df704cdf81482ba3cfcba15850157faf42a090c537b81900e200f6ff5df`.

## Revalidación B11

Binario congelado: `4262d76686527cad60b39b493f75da689c2fe64929a4737d180213f14a2109cc`. Fuente, paquete, contador y testexe tienen manifiestos separados en `candidate-b11`. Este candidato sigue bloqueado.

| Comprobación | Resultado |
|---|---|
| Calidad reservada | Recall medio 50 %, identificadores 100 %, lenguaje natural 0 %. Precisión media 65 % y cero rutas no pertinentes. Cero pistas automáticas en las cinco negativas. Corpus y etiquetas sin cambios. |
| Públicos nuevos | Cortas 20/20, plurales 10/10, grafo 3/3; negativos y rutas prohibidas cero. Prosa larga 0/8, sigue fallando. Los conjuntos anteriores conservan sus resultados, incluida la limitación original 22/24. |
| Consultas listas, 10k | Contexto p95 32,489 ms; impacto 18,849 ms. |
| Consultas listas, 100k | Contexto p95 59,025 ms; impacto 13,534 ms. Las cuatro latencias cumplen. El proceso 100k no terminó al cerrar stdin en diez segundos; el ensayo conserva fallo global y no acredita cierre correcto. Sus 201 respuestas quedaron guardadas. |
| Presupuesto completo | Hasta 1.400 tokens y 4.594 bytes en escala; hasta 534 tokens y 2.271 bytes en calidad. El informe de cada ensayo registra el SHA del contador utilizado. |
| Caché léxica 3 | Migración real de 302 documentos, interrupción/reclamación y pin del formato destino aprobados. Oráculos completos de 10k/100k forman snapshots 3, conservando hechos y tablas no léxicas; la migración grande por lotes permanece atribuida a B9. |
| Estático y focales | Clippy sin advertencias; 26 pruebas de contexto y focales de conexión residente, migración y términos de código aprobados. La suite completa final sigue pendiente. |

Artefactos: `quality-b11-public-aggregate.json` SHA `d79c4e74394caef47b2520f2131163a5b861ca17d1865a20645fd8ff07352732`, `b11-lexical-oracle-snapshots-01/summary.json` SHA `68e291c1df91560065ce0cb12acc7c938c5688ff535f58a059a8d69336137574` y `b11-ready-ftsv3-01/postprocess-summary.json` SHA `37dae84c34a6615febe977cfcf0194123706314e75baaf89a395789e333e5840`.

## Revalidación B12

Binario congelado: `b026b66972346024217d8302394397ddd24d3c9acf31450edeae50c0fe199e6c`. Contador: `380b637132bd3818fc0d6402eae07338ba1ce39f3c8b3fedc97d2b6230e1457a`. Este candidato sigue bloqueado por calidad y hooks.

| Comprobación | Resultado |
|---|---|
| Calidad reservada | Recall medio 50 %, identificadores 100 %, lenguaje natural 0 %, precisión media 65 % y cero rutas prohibidas. Las consultas explícitas CLI/MCP estaban listas; las quince consultas de lenguaje natural, incluidas cinco negativas, examinaron 871 candidatos sin devolver resultados. Cero pistas automáticas en las cinco negativas. |
| Públicos | 174 consultas por CLI y las mismas 174 por MCP, con igualdad de contenido y orden. Prosa larga 8/8; se mantienen los demás resultados públicos y la limitación original 22/24. Cero rutas prohibidas y 52 negativas vacías. |
| Consultas listas, 10k | Contexto p95 29,785 ms; impacto 18,780 ms. |
| Consultas listas, 100k | Contexto p95 63,576 ms; impacto 19,236 ms. Las 402 respuestas están listas, sin análisis de fuentes. Ambos procesos cierran normalmente dentro del límite original de diez segundos. |
| Presupuesto completo | Hasta 1.400 tokens y 4.594 bytes en escala; hasta 534 tokens y 2.271 bytes en calidad. Cumple los límites completos, sin quitar campos del resultado. |
| Preparación del ensayo | El cierre lento B11 se reproduce sin consultas. Persistir exclusivamente la copia privada antes de iniciar MCP elimina la deuda de escritura de la copia; sus hashes permanecen iguales. La preparación queda fuera del tiempo medido y no cambia durabilidad ni checkpoints del producto. |
| Hooks híbridos, diagnóstico frío | Cuatro hooks MCP, cuatro bootstraps asíncronos y cinco comandos conservados. Inicio MCP 358 ms, prompt 168 ms y reinyección 127 ms en un único diagnóstico; no son veinte muestras. El SDK no publica notificaciones RPC de hooks asíncronos, por lo que su duración completa sigue pendiente de instrumentación. Se conserva el diagnóstico fallido por esa omisión. |
| Regresión Rust | 313 pruebas pasaron y dos fallaron por consultar una tabla ausente en una fixture limpia. Corregidas únicamente las aserciones, las cinco pruebas focales de bootstrap pasan. Clippy pasa sin advertencias. La suite completa final sigue pendiente. |

Artefactos: `quality-b12-public-aggregate.json` SHA `95435569e4a9748c1cae6bf9e400b8eaf34741b07cd8bc18f5961a4d19474641`; `quality-context-domain-terms-01/b12-public-complete-01/closure.json` SHA `2bc629d74a3b07d67c2040df2f9e51edbdfd307f719a51045a5e665bae9c6c4e`; `b12-stdio-shutdown-causal-comparison.json` SHA `8382a90826d1457831ad6279e18d1b2a8723b3a452094b7af7dbe4ba548b97a7`; y `hybrid-native-cold-b12-01`.

La escala se conserva en la raíz histórica de benchmark: `b12-ready-ftsv3-durable-01/summary.json` SHA `a89758e7067f89eadd19ad2f1157985cf57e8a460d9630efe4fcebe87591d216`, con auditoría de integridad SHA `1f5fd46f7f0a57f6293a297b323798620bfc2e82938911321f38ae01e8b5b31b`.

## Revalidación B13 y B14

El binario B13 `ac3bf0fc83f0c49a5fbc7d1adc2dbf57ace0a8db14bb97485035573093115ae8` agrega coincidencias de varias funciones del mismo archivo cuando la consulta explícita queda sin candidatos. Conserva el límite de 128 coincidencias y expande únicamente los símbolos que aportan términos por nombre. Pasaron las 31 pruebas Rust de contexto. De las 190 consultas públicas por transporte, las 174 anteriores mantienen sus respuestas, incluida la limitación 22/24. Los 16 controles nuevos acreditan la recuperación por archivo, la separación entre archivos y la conservación de los selectores numéricos.

En el corpus reservado el recall subió del 50 % al 65 %, con 10/10 en identificadores y 3/10 en lenguaje natural. Inglés alcanzó 80 % y español 50 %. La precisión media fue del 60,40 %. No hubo rutas prohibidas ni pistas automáticas en las cinco negativas. El máximo completo fue de 668 tokens y 2.810 bytes. El agregado `quality-b13-public-aggregate.json` tiene SHA `90267913212e6464faf97d0b4894866e28646921206056f74fe3130bc0d67a82`. Los conjuntos públicos están en `quality-file-granularity-01/candidate-b13-public-01`.

La prueba fría de Windows B13 identificó al servidor MCP como padre del worker. El proceso salió con código 1 al cerrar la aplicación, pese a seguir habilitado y sin orden de parada. B14 delega el arranque del worker al comando del plugin en Windows. En `hybrid-native-cold-b14-05` el mismo worker sobrevivió al cierre, con identidad y control estables. Se verificaron tres peticiones al proveedor local, una compactación y la entrega de contexto sin duplicar eventos. La parada por API y el inventario final confirmaron la limpieza. Se conserva el intento 04 cuyo monitor perdió la identidad de un descendiente.

El binario B14 `b064229ea4b6322b701733645709c0d25e981620688d744ec6adb562cca1e6a5` pasó las pruebas del canal autenticado. El primer diagnóstico de latencia falló porque el catálogo de herramientas opcionales se fijó antes de estar listo MCP. El siguiente esperó el aviso oficial de disponibilidad y conservó la espera en el tiempo desde el arranque hasta el proveedor. Durante pruebas concurrentes un comando agotó su plazo. Las tres sesiones exclusivas de `hook-native-b14-3-03` completaron el flujo con máximos de 891,50 / 771,99 / 817,85 ms. Estos diagnósticos no acreditan el p95 de 20 sesiones.

## Revalidación B15

El ejecutable `8f5426ccb35624ae7eb183b146a9f0536ee569147dde84d0615082c31910ea85` incorpora vocabulario bilingüe adicional y permite completar resultados parciales con archivos que reúnen más conceptos. Pasaron 33 pruebas Rust del selector. En las 20 tareas públicas nuevas sobre el código de cdx-mem se pasó de 6 a 18 aciertos, 9 por idioma. Las dos omisiones restantes corresponden al canal IPC. Ocho de las doce consultas genéricas de diagnóstico siguen dando resultados explícitos. La comprobación de las 190 consultas públicas anteriores conservó los 174 resultados MCP comparables con B12 y los controles de granularidad. Los dos casos históricos de nombres sensibles siguen omitidos.

En el corpus reservado el recall@10 se mantuvo en 65 %. Diez de diez identificadores y tres de diez tareas en lenguaje natural acertaron. No aparecieron rutas prohibidas ni pistas automáticas en las cinco negativas. El máximo fue de 668 tokens por resultado completo y 2.810 bytes por respuesta. El agregado `quality-b15-public-aggregate.json` tiene SHA `a4d52d78260e27b2ef0750321aaa024e897e967cc9b03d6d7b65d14c9a57d175`. La comprobación reservada cerró con error por calidad y sin auxiliares de prueba pendientes.

## Revalidación B16

El ejecutable `25abff13228ff44848ac5320a8d18d9588d5f30a54257eb6185e43fe120c5754` reúne evidencia de términos observados cuando la pregunta incluye vocabulario ausente. Una primera ejecución de Rust detectó una asociación incorrecta de una pregunta sobre pendientes con `open_chat`. Se retiraron equivalencias demasiado amplias y se repitieron las 33 pruebas con éxito.

El recall@10 reservado alcanzó el 90 % en ambos idiomas. Las consultas por identificador lograron 10/10 y las de lenguaje natural 8/10. La precisión macro fue del 49,04 %. Las tres rutas prohibidas en lenguaje natural bloquean la entrega. Las negativas automáticas pasaron 5/5. Máximo de 647 tokens y 2.715 bytes. El agregado `quality-b16-public-aggregate.json` tiene SHA `0904b3fe0304ff279ed7262abd0d31a5573268b016b59755b9487c7fc5609dab`.

## Revalidación B17 y B18

B17 limitó la expansión de referencias a coincidencias completas. El recall@10 reservado bajó al 85 % con dos rutas prohibidas. La precisión macro mejoró al 70,83 %. El agregado `quality-b17-public-aggregate.json` tiene SHA `54b5a5fd5a0cf9a3abcfc7dbbe7ac09a29509acfafe4f61d1a25f7916cf8b125`.

En las 20 preguntas públicas sobre el código de cdx-mem, B17 mantuvo los 18 aciertos y redujo de 127 a 61 las filas devueltas. Nueve preguntas recuperaron símbolos de pruebas. El diagnóstico no atribuye el origen de las coincidencias colectivas a un único símbolo. En otro control público, una ruta con dos números y varias funciones pasó de recuperar 5/5 archivos a 1/5. Cada función aportaba sólo una parte de la evidencia y se perdían las relaciones del conjunto.

B18 permite que una referencia complete conceptos que faltan en el archivo de origen. Pasaron las 35 pruebas del selector. Se conservó B18 como diagnóstico local sin volver a ejecutar el corpus reservado antes de corregir también el control con dos números.

## Revalidación B19

El ejecutable `fc36b3e205f7106cc0e6eb27f4a8d00013c6580957aaae8bfcadeb37ef6a6d79` y el contador `380b637132bd3818fc0d6402eae07338ba1ce39f3c8b3fedc97d2b6230e1457a` quedaron congelados con 92 archivos y el binario de pruebas. El manifiesto `candidate-b19/manifest.json` tiene SHA `90cd1ac9d911eec5b6e77314edb009493eb28efb7ce07c4edab5f626147ce7c6`. Se verificaron las 36 pruebas del selector y Clippy. Para una coincidencia parcial por símbolo, se tiene en cuenta la cobertura de las demás funciones del mismo archivo antes de decidir qué relaciones explorar.

### Calidad y presupuesto

| Grupo reservado | Recall@10 | Precisión macro con resultados | Rutas prohibidas |
| --- | ---: | ---: | ---: |
| Español | 90 % | 55,56 % | 0 |
| Inglés | 90 % | 87,78 % | 2 |
| Total | 90 % | 71,67 % | 2 |

Se recuperaron las rutas solicitadas en los diez casos con identificadores y en ocho de las diez tareas en lenguaje natural. Las cinco negativas no recibieron pistas automáticas. La referencia 0.9.0 carece de la herramienta de código y su recall no es comparable. La respuesta más larga del candidato utilizó 534 tokens en el resultado MCP completo y 2.271 bytes en la trama. El agregado `quality-b19-public-aggregate.json` tiene SHA `ddfa3e201ab9859f1ec1ab330479c785592d9b014926250d0e439a8cf3e58884`. Se mantuvieron las huellas del corpus y hubo cero llamadas a modelos. El controlador cerró con error por las rutas prohibidas, sin procesos de prueba pendientes.

### Rendimiento con índice listo

| Archivos | p95 contexto | p95 impacto | Máximo de tokens completos | Máximo de bytes |
| ---: | ---: | ---: | ---: | ---: |
| 10.000 | 34,302 ms | 19,816 ms | 1.365 | 4.547 |
| 100.000 | 68,715 ms | 21,500 ms | 1.400 | 4.594 |

Se hicieron 100 consultas distintas por acción y escala con MCP persistente. Las 402 respuestas, incluidos los controles, estaban listas, sin errores ni análisis de fuentes. Los procesos cerraron normalmente. El contador midió el resultado completo. El resumen de `b19-final-validation-02/n100` tiene SHA `a26cb5711527ea9ccba524c5832bf2568a1ddb4a97d8790f1ae3d0bf3becd4d3` y la auditoría independiente de 486 comprobaciones tiene SHA `8ee0f3922284ee3c3e39229edb9c1bcad49dfb8ad00519a782578649a71c3dbf`.

Se reutilizaron las copias verificadas de formato 3 con persistencia previa a la medición. Las 17 comparaciones del motor acreditan la equivalencia de publicación con los oráculos anteriores. No se repitió la indexación completa de 100.000 archivos. Pasaron la migración por lotes de 302 documentos y la recuperación del cursor. Se conservan el primer fallo del comprobador, que buscaba un archivo inexistente en la referencia, y el filtro de recuperación que seleccionó cero pruebas. Se corrigieron fuera del producto y se exigió que cada ejecución focal ejecutase su prueba.

### Arranque en frío

La prueba `hybrid-native-cold-b19-01` empezó sin worker ni runtime externo. El mismo worker sobrevivió al cierre de la aplicación y se detuvo por API. El inventario final quedó vacío. El resultado tiene SHA `3845de73ccbddb86ab648972eca8ba1f22ecd1315381027db9c398892af981bf`. Se mide aparte del p95 con índice listo.

## Candidato B20 (histórico, no aprobado)

El selector compara la cobertura de los símbolos por separado de la cobertura colectiva. Si hay varios símbolos con distinta cobertura, conserva los más completos y sus empates después de validar las rutas. Las 37 pruebas del selector pasaron. El ejecutable `97e82a4549c88db427e82f7addec4e798d46a59a5ff114ee88283965628809c3` se congeló con el mismo contador que B19. El manifiesto `candidate-b20/manifest.json` tiene SHA `b51171bac3e8791c9f740dec6995321604839feb0e2d822a6f81412033a705bf`.

La evaluación reservada produjo las mismas métricas por idioma, estilo y presupuesto que B19. Sigue fallando por dos rutas prohibidas en inglés. Las cinco negativas automáticas volvieron a pasar. La ventana terminó sin procesos de prueba pendientes. SHA de `quality-b20-public-aggregate.json` `b3c0acb026b3f2c682a1da26adf4811d045308a003ece182317c7e96707ecef2`.

| Archivos | p95 contexto | p95 impacto | Máximo de tokens completos | Máximo de bytes |
| ---: | ---: | ---: | ---: | ---: |
| 10.000 | 31,958 ms | 20,971 ms | 1.365 | 4.547 |
| 100.000 | 64,347 ms | 18,167 ms | 1.374 | 4.576 |

Pasaron la comprobación del motor, la migración de 302 documentos, la recuperación y las 486 comprobaciones independientes. Se registraron 402 respuestas listas sin errores ni análisis de fuentes. En `b20-final-validation-01/n100` el resumen tiene SHA `17eaac098aa6a0df06067911a1f8ae13611c719c1a3b19c8310b8b9104a238e6` y la auditoría tiene SHA `90b53c2477335a607e03dcb3439b1416d48d8d95613b668cd069133156b9a113`. La prueba fría `hybrid-native-cold-b20-01` confirmó la continuidad del mismo worker y su parada sin procesos residuales. SHA del resultado `694db35ac4c02a576ea132dfd9fe6924aab7002cc4e62560236e5182f4b01277`.

Las 222 consultas públicas de B20 dieron resultados idénticos por CLI y MCP con el índice listo y cero análisis de archivos. Se conservaron las 174 respuestas comparables con B12, incluidas las dos omisiones históricas de nombres sensibles. Los 16 controles de granularidad pasaron. Se recuperaron las cinco rutas del caso compuesto con dos números, con cuatro relaciones examinadas. En las 20 preguntas públicas sobre cdx-mem se mantuvieron los 18 aciertos y las filas devueltas bajaron de 53 en B19 a 45 en B20. Las dos preguntas sobre IPC siguen sin recuperar el archivo esperado. Ocho de las doce consultas genéricas explícitas devolvieron resultados. Este último diagnóstico es distinto de las cinco negativas automáticas reservadas.

### Veinte sesiones nativas B20

Se conservaron las 20 sesiones consecutivas en Windows con Codex CLI 0.174.0. En cada una se comprobó el catálogo, la entrega de contexto, la compactación, la reinyección, las tres peticiones al proveedor local y el cierre normal de la aplicación y del worker. El resultado de latencia falló en las tres clases. El informe `hook-native-b20-20-01/result.json` tiene SHA `05081b37f5e948dbf13ba17e168960021985269cc2052ebfbc748207bb732a49`.

| Evento | p50 completo | p95 completo | p95 de la herramienta MCP | Objetivo |
| --- | ---: | ---: | ---: | ---: |
| Inicio | 938,90 ms | 1.325,70 ms | 767 ms | ≤ 750 ms |
| Consulta | 760,61 ms | 859,93 ms | 356 ms | ≤ 750 ms |
| Reinyección | 791,79 ms | 1.085,20 ms | 322 ms | ≤ 750 ms |

La columna completa usa el mayor tiempo entre la herramienta MCP y el comando asíncrono de arranque del worker en cada sesión. Para el comando se suman los intervalos activo e inactivo de la traza del host y un margen conservador de redondeo, con calibración frente a los comandos síncronos. El percentil se toma en la posición 19 de 20. El comando de arranque determina los tres p95. La propia herramienta MCP también superó el objetivo al inicio. El tiempo p95 desde la apertura de la aplicación hasta el primer envío al proveedor fue de 6.329,07 ms, incluyendo la espera del catálogo.

La prueba espera la notificación de disponibilidad antes del turno, sin precargar el runtime externo. Si el usuario envía una petición antes de que el servidor opcional esté listo, el host puede fijar el catálogo sin sus herramientas. Los pilotos con una comprobación del bloqueo en PowerShell y con otro mecanismo de espera del índice tampoco cumplieron la meta de inicio. Esos cambios experimentales no se distribuyen.

### Actualización y aislamiento de B20

La ejecución `suite-controlled-b20-final-01` pasó la actualización de 0.9.0 a 0.10.0 en un perfil temporal, la reconstrucción, la desinstalación conservando la base y la purga independiente. El informe de actualización tiene SHA `836c8c42a20e1033a9aec9ff72eddc85efc55ab1cb992363afc6a0afd4108903`.

Las seis verificaciones de aislamiento cubrieron rutas idénticas entre proyectos, worktrees, cambio de rama con trabajo anterior, exclusiones modificadas, enlace externo y purga sin afectar al proyecto vecino. Pasaron las comprobaciones de limpieza. SHA de aislamiento `42a038ecd3aa359e56f4887b4b8e5a4a5e6363872cec842e086e1bc34643b474`. Las dos rutas prohibidas en la evaluación de calidad siguen siendo un fallo de selección independiente.

### Pruebas funcionales de B20

La suite Rust ejecutó 325 pruebas del binario y una del contador sin fallos. Cinco diagnósticos manuales permanecieron excluidos de la ejecución automática. Pasaron el formato, Clippy, los dos launchers, el catálogo, los controles de IPC y la captura con el paquete instalado. Al interrumpir el cliente antes de `Stop`, el proveedor local registró `WinError 10054` al enviar cabeceras. El ensayo de interrupción pasó y confirmó la continuidad del worker.

La regresión de admisión entregó tres pistas tanto en el control como en las tres demoras forzadas. Cada caso tuvo un único evento, cero errores de encolado y parada completa del worker. La comprobación incremental pasó 26 controles con 64 archivos. Sin cambios se enumeraron 64, se leyeron cero y se analizaron cero. Tras modificar tres archivos Rust se enumeraron 64, se leyeron tres y se analizaron tres. Estas comprobaciones de incrementalidad son independientes de las mediciones de consultas sobre 10.000 y 100.000 archivos.

La suite `build.ps1 -Test` terminó con código 0. Pasaron las pruebas de acceso progresivo, coste del catálogo, observador, recuperación de recuerdos, contexto nativo con 31 sesiones y los nueve grupos del ciclo de vida. En `suite-controlled-b20-final-01`, el informe `full-suite-result.json` tiene SHA `e91ef0561871b84103fb7773cd48085ec2e6cac5c3cd793d9dad4889a00b5bc2`. La auditoría tiene SHA `2ef03f864ee24e30eb59954dd2384ff8bd9f05eb897094febf89760ac2d9ec7a`. Registra `tests_passed=true` y cero procesos de memoria al cierre. El estado global es `awaiting_host_reconnection` porque las pruebas aisladas no verifican la reconexión del transporte real.

La compilación del contador como ejemplo independiente produjo una huella distinta de la compilación conjunta con el binario. Se conservaron ambos ejecutables y se cotejaron los 402 resultados MCP y sus 402 textos. Las 804 cuentas coincidieron. La compilación conjunta final reprodujo las dos huellas originales. El informe `b20-counter-parity-01.json` tiene SHA `389422e8fa15025ea5dfdcdc9767eea30960f47001ad7143790e29c2566c86d4`.

## Corrección de las rutas prohibidas en B21

Una rutina local de diagnóstico cruzó los identificadores del evaluador y devolvió únicamente categorías y conteos. Las dos rutas prohibidas de B20 procedían de tareas negativas con `file_task_match`, dos conceptos respaldados y ninguna relación de grafo. Los contenidos de las consultas y las etiquetas permanecieron fuera del ajuste del producto. La taxonomía está en `quality-blind-taxonomy-01/b20-blind-forbidden-taxonomy-v2.json`.

Se modificó una condición del selector. Una coincidencia colectiva que cubre menos de la mitad de la pregunta necesita tres conceptos. La regla de dos conceptos con al menos la mitad de cobertura se conserva. La regresión pública distingue dos conceptos incidentales frente a tres conceptos repartidos entre funciones, y conserva empates, exclusiones y consultas numéricas. Un primer intento detectó una expectativa incompatible de una prueba anterior. Sus datos se cambiaron para seguir comprobando el orden entre cuatro y tres conceptos en una pregunta de nueve términos.

B21 pasó las 37 pruebas del selector y la evaluación reservada. Recall@10 del 90 % en español y en inglés, cero rutas prohibidas y cinco negativas automáticas sin pistas. Máximo de 534 tokens completos y 2.271 bytes. Su ejecutable es `3cf9f8c99454a7a3becbfb7b196956ef9bb32779dbfb3c45ceb7ae9a5a2c3a53`. El agregado `quality-b21-public-aggregate.json` tiene SHA `0e4e06b6e49f7763be1b1c155963a191af87eaf7a0365e9d07322618be264ad6`.

Las 222 consultas públicas conservaron la paridad CLI/MCP y cero análisis de fuentes. Se mantuvieron los 18/20 aciertos sobre el código público, las 174 respuestas comparables y las cinco rutas del control numérico compuesto. Ocho de las doce consultas genéricas explícitas de diagnóstico siguen devolviendo resultados. Ver `quality-file-granularity-01/b21-public-checklist.json`.

## Integración de Windows

El código de Codex CLI 0.174.0 sitúa el servidor MCP en un Job que impide separar sus hijos y se termina al cerrar la aplicación. Un proceso hijo no puede separarse cuando su Job inmediato lo impide, aunque un grupo superior lo permita. [Microsoft documenta este comportamiento de los Jobs anidados](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs).

Se implementó y validó un arranque mediante una tarea temporal del usuario, sin triggers, contraseña ni elevación. La tarea usa la imagen del runtime y se retira al comenzar. El worker conserva el bloqueo, los controles de parada y las comprobaciones de generación existentes. El ensayo previo con un proceso sintético confirmó registro y ejecución con el token no elevado del usuario. El primer ensayo con el producto detectó la omisión de `RunLevel` en el XML normalizado por Windows. El siguiente arrancó el worker, pero detectó una consola visible. Ambos fallos y su limpieza se conservan. La versión final comprueba el XML normalizado y desacopla la consola del worker. Este arranque requiere el servicio Programador de tareas y una sesión iniciada del usuario, y rechaza `%` en las rutas de acción, según el [contrato](../reference/codebase-contract.md).

El diagnóstico `hook-native-b22b-3-01` completó tres sesiones con índices listos. Inicio entre 335 y 362 ms, consulta entre 154 y 180 ms y reinyección entre 142 y 158 ms. El comando auxiliar ya no está declarado en esos eventos. Sus duraciones corresponden a las llamadas MCP completas, incluida la admisión del worker cuando se necesita. Este diagnóstico no acredita el mínimo de veinte sesiones.

## Validación final de B22d

El ejecutable final `fb050b6d558d465b0167bbdf80b4ae37d35a85207e828db800403a6cdc14e4ac` quedó congelado con 94 archivos de fuente y configuración. El manifiesto `candidate-b22d/manifest.json` tiene SHA `4ca205db0a500479b04e88e7dc2acb4b384d4b8dab5781b7b97660fdd6b85d59`.

La calidad reservada pasó sobre ese ejecutable con un 90 % de recall@10 por idioma, cero rutas prohibidas y cinco negativas sin pistas automáticas. Se conservaron corpus, etiquetas, límites y umbrales. Máximo de 534 tokens completos y 2.271 bytes. El agregado `quality-b22d-public-aggregate.json` tiene SHA `bed6ef006030bbb0d207f98cad80fb8f68f6c40c3779ca2c206cfa2adec04da4`. Las 222 consultas públicas dieron paridad CLI/MCP y cero análisis. El checklist público tiene SHA `845c503379fa9b363eba2988f3c80d90d0bf8aa36ed72d4a17c1c2faee1b34d5`.

| Evento nativo | Muestras | p50 completo | p95 completo | Límite |
| --- | ---: | ---: | ---: | ---: |
| Inicio | 20 | 300,5 ms | 324 ms | ≤ 750 ms |
| Consulta | 20 | 144 ms | 173 ms | ≤ 750 ms |
| Reinyección | 20 | 135,5 ms | 155 ms | ≤ 750 ms |

Las veinte sesiones conservaron el catálogo, el contexto, la compactación, la reinyección y el cierre. Se midieron las llamadas MCP completas del producto, que ahora declara cuatro herramientas de hook y cinco comandos para los otros eventos. La llamada admite el worker cuando hace falta. El código de cuatro comandos auxiliares dejó de formar parte de la configuración. No se descartaron muestras ni se cambió el umbral. SHA de `hook-native-b22d-20-01/result.json` `7337dc85dcbb29cdee0af9b1ccd0ea1cf8df76329f87e5f4544c33bf7256b4b1`.

| Archivos | Contexto p95 | Impacto p95 | Tokens completos máximos | Bytes máximos |
| ---: | ---: | ---: | ---: | ---: |
| 10.000 | 26,043 ms | 13,615 ms | 1.365 | 4.547 |
| 100.000 | 56,272 ms | 13,021 ms | 1.374 | 4.576 |

Se verificaron 402 respuestas listas, 100 consultas diferentes por acción y escala, cero errores y cero análisis de fuentes. El resumen `b22d-final-validation-01/n100/summary.json` tiene SHA `3fb06c8e7bbc2004cb7ec20942e544a5494a7262d3e9de7c52a653279bc2b12a` y su auditoría independiente tiene SHA `7f3648d8114c8138ae8d09b99899dca0fa47bcb2e5f4036cbe6ea5c08cd38914`.

El ensayo `worker-host-b22d-01` verificó una llamada de hook de 362,09 ms y observó al worker listo a los 844,25 ms desde la petición. El mismo PID e instante de creación sobrevivieron a la terminación del Job MCP. Quedó un único evento capturado, sin ventanas del worker y sin tareas o archivos de lanzamiento residuales.

La prueba fría de Codex `native-cold-b22d-02` comenzó sin worker ni runtime externo. Midió 533 / 146 / 142 ms para inicio, consulta y reinyección, y verificó el mismo worker vivo al cerrar la aplicación, tres peticiones al proveedor, una compactación y parada posterior completa. SHA del informe `dc06a0f35b8e4ae0c287622934533a4f0823a2678136555e8670f23901883b95`. Se conserva el intento 01, cuyo monitor atribuyó al nuevo proceso un hijo anterior por reutilización de PID. El monitor corregido compara la creación del hijo con la del padre consultado mediante su handle retenido. No se detuvo ni modificó el proceso ajeno.

La revisión independiente `b22d-final-peer-audit-02/final-peer-audit.json` pasó 1.279 comprobaciones. Recalculó percentiles desde los datos, contrastó nueve declaraciones del producto en los veinte perfiles y la sesión fría, y verificó integridad de tramas MCP y cierre de perfiles aislados. SHA `d5c50bfc5dd3b5519d6badbf9b4d26ce6cfa6800f20ec89ebb4e64d7e94527c6`. Se conserva el primer comparador que usó una definición diferente del p50 y una precisión incompatible con los resúmenes de tres decimales. Los datos y los límites originales permanecieron intactos.

La suite principal de Rust de B22d pasó 330 pruebas y dejó seis diagnósticos manuales excluidos. La prueba del contador pasó. El diagnóstico ignorado del nuevo componente se ejecutó explícitamente entre sus cuatro pruebas focales y comprobó la recuperación de tareas propias sin ejecutarlas, incluidas las situaciones con base eliminada, imagen retirada y archivo sin tarea.

## Cierre funcional de B22e

B22e conserva exactamente el ejecutable y el contador de B22d. Los 94 archivos congelados difieren únicamente en `build.ps1`, que conserva los artefactos de IPC y del arranque de Windows, y en `tests/memory_worker_ipc.py`, que incluye el error interno y el de limpieza en su mensaje final. No cambian las aserciones, los tiempos límite ni el código del producto. El manifiesto `candidate-b22e/manifest.json` tiene SHA `d1096dbd4d7291a04426c9b56d7401769aeb59ebcd20f1b6501e559c7ff0cda4`.

La primera suite de B22d falló en IPC. El directorio temporal se eliminó y el mensaje final no conservó la causa interna, por lo que ese fallo permanece sin atribución. El recheck aislado con artefactos persistentes pasó. La suite completa de B22e pasó también IPC y el arranque autónomo del worker. No se relajó ninguna comprobación para obtener esos resultados.

`suite-controlled-b22e-final-01` pasó actualización desde 0.9.0, conservación de recuerdos y relaciones, reconstrucción, desinstalación conservando la base y purga independiente, todo en perfiles temporales. SHA de actualización `ebe6aacdf96ccc3852a77204199f01ee3fb3c65a581888b1003596f614741a8a`. El aislamiento pasó entre proyectos, worktrees, ramas, cambios de exclusiones, enlaces externos y purga. SHA de aislamiento `0c2f8a6d000874c1d5284eb020afd9043105cacee07e8ea45b1d563e279c3fcb`.

`build.ps1 -Test` terminó con código 0 sobre el mismo ejecutable medido. Pasaron 330 pruebas Rust y una del contador, los launchers, catálogo, captura, interrupción antes de `Stop`, admisión, incrementalidad, acceso progresivo, coste del catálogo, observador, recuperación, 31 sesiones de contexto nativo y los nueve grupos del ciclo de vida. En admisión, el control y las tres demoras conservaron tres pistas, un evento de inicio y cero errores de encolado. Con 64 archivos, la prueba incremental leyó y analizó cero sin cambios y tres tras modificar tres archivos Rust.

El informe `full-suite-result.json` tiene SHA `d29dd388fd767045049cbd2c4b5e2fc4ea46f10e6e42c8ceea3453f14d9c8464`. La auditoría `quiesce-audit.json`, SHA `9703e4a9e3b0b68e5a84e7747609c86eee2c0bf8bf6e94e59c49453595b3067f`, registra `tests_passed=true` y cero procesos de memoria al cierre. Su resultado global conserva `passed=false` y `state=awaiting_host_reconnection`, porque también exige la reconexión del transporte del chat. La llamada real posterior a `memory_status` devolvió `Transport closed`, según `host-reconnection-b22e-01.json`. La reconexión es un pendiente operativo del chat de validación y no se presenta como comprobada.

## Espera del manifiesto IPC en B22f

Una serie adicional de cinco ejecuciones focales de B22e pasó cuatro y falló en la cuarta con `PermissionError` al leer `memory.hook-ipc.json`. El fallo ocurre dentro del arranque de la fixture, antes de registrar el worker en el informe y antes de probar bootstrap, ACL, HELLO o ACK. Se conservan los cinco resultados, incluido el fallo, en `b22e-ipc-repeat-manifest.json`. No se atribuye retrospectivamente esa causa al primer fallo de B22d, cuyo detalle se perdió.

El lector de disponibilidad de la fixture ahora considera ausente o temporalmente inaccesible el manifiesto y conserva su espera máxima de diez segundos. Un error permanente sigue agotando el plazo. El JSON inválido sigue fallando inmediatamente y las comprobaciones de identidad, permisos y protocolo permanecen intactas. La comprobación determinista usa un archivo propio y un handle exclusivo de Windows. Reproduce el mismo `PermissionError`, verifica lectura tras liberar el handle y rechazo de JSON inválido, con cuatro controles y ningún proceso del producto.

B22f congela únicamente ese cambio de prueba respecto a B22e. El ejecutable, el contador, el paquete y todo el código Rust siguen siendo los que pasaron calidad, latencia y suite completa. Manifiesto `candidate-b22f/manifest.json`, SHA `07f04ff897f17ca09156733fe791a40161990b9271495e727cf5fdf177c55248`. La suite completa se atribuye a B22e y la validación focal de la fixture corregida a B22f.

Las cinco repeticiones de B22f pasaron en 8,477 / 7,468 / 7,726 / 7,494 / 7,868 segundos, sin reintentos. Cada una confirmó los cuatro controles del lector, los catorce controles del cliente y la integración completa de IPC, con parada del worker y retirada del manifiesto. El inventario final quedó vacío. SHA de `b22f-ipc-repeat-manifest.json` `e855d854bb5b3db859bf369329326b885b5772882c5dcadf6d670212af9bfc44`. Son comprobaciones funcionales y no sustituyen las veinte mediciones nativas de latencia. Se archivaron también las dieciocho salidas `result.json` de la suite completa fuera de `target`, en `suite-controlled-b22e-final-01/retained-result-summaries`, para conservarlas al limpiar el árbol de compilación.

Las 804 cuentas de tokens obtenidas con los dos modos de compilación del contador coincidieron sobre 402 resultados MCP y sus textos. `b22e-counter-parity-01.json` tiene SHA `389422e8fa15025ea5dfdcdc9767eea30960f47001ad7143790e29c2566c86d4`. La compilación conjunta final reprodujo el ejecutable `fb050b6d…` y el contador `380b6371…` originales.

## Checklist de cierre

- [x] Corpus reservado de B21 con recall@10 ≥ 90 %, sin rutas prohibidas ni pistas automáticas en negativas.
- [x] Repetir la evaluación reservada sobre el candidato final B22d de Windows.
- [x] Cien consultas listas por acción y escala con p95 < 200 ms en 10k y 100k, sin análisis de fuentes durante la consulta.
- [x] Veinte sesiones nativas de B22d con p95 ≤ 750 ms para inicio, consulta y reinyección, midiendo los handlers configurados completos y sin descartar muestras.
- [x] Resultado MCP completo ≤ 2.000 tokens en los casos medidos y trama dentro de 64 KiB.
- [x] Migración léxica de B22d, equivalencia con el oráculo de formato 3 y recuperación. Aislamiento, actualización y purga revalidados en B22e con el mismo producto.
- [x] Reconciliación incremental de B22e con los contadores de cero y tres análisis en la prueba integrada de 64 archivos.
- [x] Suite completa de B22e y preservación del fallo IPC anterior y su recheck, con diagnósticos persistentes en las ejecuciones siguientes.
- [x] Corregir la espera inicial de la fixture IPC, reproducir el bloqueo de lectura con un handle propio y pasar cinco repeticiones B22f sin reintentos.
- [x] Paquete regenerado e integridad de las 94 fuentes y archivos de configuración, binarios, corpus y checklists. Ver `integrity-b22f-closure-01.json` en la carpeta de evidencia.
- [x] Intentar la consulta real de memoria y registrar su resultado sin confundir limpieza con reconexión. El transporte del chat permanece cerrado.

Al cerrar esta evaluación quedaba pendiente reconectar el MCP del chat. La [instalación real posterior](host-installation-0.10.0.md), autorizada por el usuario, resolvió ese pendiente y validó herramientas MCP en la app y en el hilo principal. Los resultados originales de transporte cerrado se conservan. Las pruebas aisladas de este informe no acreditan GUI, autenticación ni modelos reales. No se ha publicado el candidato.
