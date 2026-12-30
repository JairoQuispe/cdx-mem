//! Bounded code selection from persisted names, references and live memories.
use super::{
    codebase_graph,
    model::{Memory, MemoryError, Result},
    retrieval,
    scope::Scope,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const VERSION: i64 = 3;
const MAX_DOCUMENTS: usize = 1_000_000;
const MAX_CANDIDATES: usize = 128;
const MAX_EDGES: usize = 256;
const MAX_BYTES: usize = 64 * 1024;
const MAX_CODE_VARIANTS: usize = 8;
const MAX_TERMS: usize = 32;
const MAX_REQUEST_WORDS: usize = 64;
const MAX_REQUEST_FRAME_WORDS: usize = 24;
const CONTEXT_EDGES_SQL: &str =
    "SELECT source_path,source_ordinal,target_path,target_ordinal,kind,source_line FROM (
    SELECT id,source_path,source_ordinal,target_path,target_ordinal,kind,source_line
    FROM codebase_edges INDEXED BY codebase_edges_source
    WHERE project_id=?1 AND source_path=?2 AND resolution='resolved'
      AND kind IN('call','method','import','path','model','xml_ref','css_class') AND target_path IS NOT NULL
    UNION
    SELECT id,source_path,source_ordinal,target_path,target_ordinal,kind,source_line
    FROM codebase_edges INDEXED BY codebase_edges_incoming
    WHERE project_id=?1 AND target_path=?2 AND resolution='resolved'
      AND kind IN('call','method','import','path','model','xml_ref','css_class') AND target_path IS NOT NULL)
    ORDER BY CASE WHEN kind='call' THEN 0 WHEN kind='path' THEN 1 ELSE 2 END,id LIMIT ?3";

fn exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )?)
}

// Split before folding case so APIClient, camelCase and snake_case share words.
fn words(text: &str) -> String {
    let chars: Vec<_> = text.chars().take(4096).collect();
    let mut split = String::new();
    for (index, ch) in chars.iter().copied().enumerate() {
        let previous = index.checked_sub(1).map(|i| chars[i]);
        let next = chars.get(index + 1).copied();
        if !ch.is_alphanumeric() {
            split.push(' ');
        } else {
            if previous.is_some_and(|p| {
                ch.is_ascii_digit() && p.is_alphabetic() || ch.is_alphabetic() && p.is_ascii_digit()
            }) || ch.is_uppercase()
                && previous.is_some_and(|p| {
                    p.is_lowercase()
                        || p.is_numeric()
                        || (p.is_uppercase() && next.is_some_and(char::is_lowercase))
                })
            {
                split.push(' ');
            }
            split.push(ch);
        }
    }
    split
}

fn terms(text: &str) -> Vec<String> {
    let split = words(text);
    let mut selected: BTreeSet<_> = retrieval::code_terms(&split).into_iter().collect();
    selected.extend(
        split
            .split_whitespace()
            .filter(|word| numeric(word))
            .map(str::to_owned),
    );
    let mut end = text.len().min(4096);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    for word in text[..end]
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| mixed_identifier(word))
    {
        // Preserve the full token too: r2d2/gpt4o must retain one-letter
        // segments, while their numeric components remain searchable.
        let whole = retrieval::code_terms(word);
        if whole.is_empty() {
            selected.insert(word.to_lowercase());
        } else {
            selected.extend(whole);
        }
    }
    selected.into_iter().take(MAX_TERMS).collect()
}

fn numeric(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

fn mixed_identifier(word: &str) -> bool {
    word.chars().any(char::is_alphabetic) && word.bytes().any(|byte| byte.is_ascii_digit())
}

// Only explicit listing-cardinality phrases are excluded. This does not parse
// an API limit or interpret arbitrary quantities as natural-language intent.
fn listing_counts(query: &str) -> BTreeSet<String> {
    // Counts require a standalone numeral; joined alphanumeric tokens are
    // identifiers, so a function such as show10files keeps its identity.
    let words: Vec<_> = query
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|ch: char| !ch.is_alphanumeric())
                .to_lowercase()
        })
        .collect();
    let mut counts = BTreeSet::new();
    let mut qualifiers = BTreeSet::new();
    for (index, word) in words.iter().enumerate() {
        let listing = numeric(word)
            && index > 0
            && matches!(
                words[index - 1].as_str(),
                "show"
                    | "list"
                    | "return"
                    | "top"
                    | "first"
                    | "last"
                    | "limit"
                    | "muestra"
                    | "lista"
                    | "primeros"
                    | "ultimos"
                    | "últimos"
            )
            && words.get(index + 1).is_some_and(|next| {
                matches!(
                    next.as_str(),
                    "file"
                        | "files"
                        | "symbol"
                        | "symbols"
                        | "result"
                        | "results"
                        | "entry"
                        | "entries"
                        | "path"
                        | "paths"
                        | "function"
                        | "functions"
                        | "archivo"
                        | "archivos"
                        | "simbolo"
                        | "simbolos"
                        | "símbolo"
                        | "símbolos"
                        | "resultado"
                        | "resultados"
                        | "ruta"
                        | "rutas"
                        | "funcion"
                        | "función"
                        | "funciones"
                )
            });
        if listing {
            counts.insert(word.clone());
        } else {
            qualifiers.extend(
                word.split(|ch: char| !ch.is_ascii_digit())
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    counts.retain(|word| !qualifiers.contains(word));
    counts
}

// Code-only spelling and language equivalents. Memory retrieval is unchanged;
// queries expand these finite variants and compare the same concepts against
// persisted words. VERSION 3 retains programming domains filtered from memories.
fn code_variants(word: &str) -> &'static [&'static str] {
    match word {
        "memory" | "memorie" | "memoria" => &["memory", "memorie", "memoria"],
        "session" | "sesion" => &["session", "sesion"],
        "file" | "files" | "archivo" => &["file", "files", "archivo"],
        "data" | "dato" | "datos" => &["data", "dato", "datos"],
        "test" | "tests" | "prueba" => &["test", "tests", "prueba"],
        "service" | "servicio" => &["service", "servicio"],
        "project" | "proyecto" => &["project", "proyecto"],
        "system" | "sistema" => &["system", "sistema"],
        "application" | "aplicacion" => &["application", "aplicacion"],
        "code" | "codes" | "codigo" => &["code", "codes", "codigo"],
        "tool" | "tools" | "herramienta" => &["tool", "tools", "herramienta"],
        "config" | "configuration" | "configuracion" => {
            &["config", "configuration", "configuracion"]
        }
        "read" | "reads" | "reader" | "reading" | "lee" | "leer" | "lectura" => &[
            "read", "reads", "reader", "reading", "lee", "leer", "lectura",
        ],
        "write" | "writer" | "writing" | "writes" | "escribir" | "escribe" | "escritura" => &[
            "write",
            "writer",
            "writing",
            "writes",
            "escribir",
            "escribe",
            "escritura",
        ],
        "cache" | "cached" | "caching" => &["cache", "cached", "caching"],
        "enqueue" | "enqueued" | "enqueuing" | "encolar" | "encola" | "encolan" | "encolado" => &[
            "enqueue",
            "enqueued",
            "enqueuing",
            "encolar",
            "encola",
            "encolan",
            "encolado",
        ],
        "batch" | "batche" | "lote" | "lotes" => &["batch", "batche", "lote", "lotes"],
        "resolve" | "resolved" | "resolving" | "resolver" | "resuelve" | "resuelven"
        | "resolucion" => &[
            "resolve",
            "resolved",
            "resolving",
            "resolver",
            "resuelve",
            "resuelven",
            "resolucion",
        ],
        "route" | "router" | "routing" | "ruta" | "rutas" | "enrutamiento" => &[
            "route",
            "router",
            "routing",
            "ruta",
            "rutas",
            "enrutamiento",
        ],
        "parse" | "parser" | "parsing" | "analizar" | "analiza" | "analisi" => &[
            "parse", "parser", "parsing", "analizar", "analiza", "analisi",
        ],
        "header" | "encabezado" | "cabecera" => &["header", "encabezado", "cabecera"],
        "retry" | "retrying" | "retrie" | "reintento" | "reintentar" | "reintenta"
        | "reintentan" => &[
            "retry",
            "retrying",
            "retrie",
            "reintento",
            "reintentar",
            "reintenta",
            "reintentan",
        ],
        "delay" | "delayed" | "delaying" | "demora" | "retardo" | "espera" => &[
            "delay", "delayed", "delaying", "demora", "retardo", "espera",
        ],
        "acquire" | "acquired" | "acquiring" | "adquirir" | "adquiere" | "adquieren"
        | "adquisicion" => &[
            "acquire",
            "acquired",
            "acquiring",
            "adquirir",
            "adquiere",
            "adquieren",
            "adquisicion",
        ],
        "lock" | "locks" | "locked" | "locking" | "bloqueo" | "bloquear" | "bloquea"
        | "cerrojo" => &[
            "lock", "locks", "locked", "locking", "bloqueo", "bloquear", "bloquea", "cerrojo",
        ],
        "cancel" | "cancelled" | "canceled" | "cancelling" | "canceling" | "cancelar"
        | "cancela" | "cancelacion" => &[
            "cancel",
            "cancelled",
            "canceled",
            "cancelling",
            "canceling",
            "cancelar",
            "cancela",
            "cancelacion",
        ],
        "request" | "solicitud" | "peticion" => &["request", "solicitud", "peticion"],
        "encode" | "encoded" | "encoding" | "codificar" | "codifica" | "codificacion" => &[
            "encode",
            "encoded",
            "encoding",
            "codificar",
            "codifica",
            "codificacion",
        ],
        "packet" | "paquete" => &["packet", "paquete"],
        "clean" | "cleaned" | "cleaning" | "cleanup" | "limpiar" | "limpia" | "limpian"
        | "limpieza" => &[
            "clean", "cleaned", "cleaning", "cleanup", "limpiar", "limpia", "limpian", "limpieza",
        ],
        "temporary" | "temp" | "temps" | "temporal" => &["temporary", "temp", "temps", "temporal"],
        "compare" | "compared" | "comparing" | "comparar" | "compara" | "comparan"
        | "comparacion" => &[
            "compare",
            "compared",
            "comparing",
            "comparar",
            "compara",
            "comparan",
            "comparacion",
        ],
        "branch" | "branche" | "rama" | "ramas" => &["branch", "branche", "rama", "ramas"],
        "rollback" | "revert" | "reverted" | "revertir" | "revierte" | "reversion" => &[
            "rollback",
            "revert",
            "reverted",
            "revertir",
            "revierte",
            "reversion",
        ],
        "transaction" | "transaccion" => &["transaction", "transaccion"],
        "validate" | "validation" | "valid" | "validated" | "validar" | "valida" | "validacion" => {
            &[
                "validate",
                "validation",
                "valid",
                "validated",
                "validar",
                "valida",
                "validacion",
            ]
        }
        "schema" | "esquema" => &["schema", "esquema"],
        "serialize" | "serialized" | "serializing" | "serialization" | "serializar"
        | "serializa" | "serializacion" => &[
            "serialize",
            "serialized",
            "serializing",
            "serialization",
            "serializar",
            "serializa",
            "serializacion",
        ],
        "record" | "registro" => &["record", "registro"],
        "allocate" | "allocation" | "allocator" | "alloc" | "reservar" | "reserva" | "asignar"
        | "asignacion" => &[
            "allocate",
            "allocation",
            "allocator",
            "alloc",
            "reservar",
            "reserva",
            "asignar",
            "asignacion",
        ],
        "buffer" | "bufer" => &["buffer", "bufer"],
        "transition" | "transicion" => &["transition", "transicion"],
        "state" | "estado" => &["state", "estado"],
        "bind" | "binding" | "bound" | "vincular" | "vincula" | "enlazar" | "enlace" => &[
            "bind", "binding", "bound", "vincular", "vincula", "enlazar", "enlace",
        ],
        "scope" | "ambito" | "alcance" => &["scope", "ambito", "alcance"],
        "dispatch" | "dispatched" | "dispatching" | "despachar" | "despacha" | "distribuir"
        | "distribuye" => &[
            "dispatch",
            "dispatched",
            "dispatching",
            "despachar",
            "despacha",
            "distribuir",
            "distribuye",
        ],
        "event" | "evento" => &["event", "evento"],
        "rebuild" | "rebuilt" | "rebuilding" | "reconstruir" | "reconstruye" | "reconstruccion" => {
            &[
                "rebuild",
                "rebuilt",
                "rebuilding",
                "reconstruir",
                "reconstruye",
                "reconstruccion",
            ]
        }
        "index" | "indexe" | "indice" | "indexar" | "indexacion" => {
            &["index", "indexe", "indice", "indexar", "indexacion"]
        }
        "report" | "reported" | "reporting" | "informar" | "informa" | "informe" => &[
            "report",
            "reported",
            "reporting",
            "informar",
            "informa",
            "informe",
        ],
        "error" | "failure" | "failed" | "fallo" | "falla" => {
            &["error", "failure", "failed", "fallo", "falla"]
        }
        "check" | "checked" | "checking" | "comprobar" | "comprueba" | "comprobacion" => &[
            "check",
            "checked",
            "checking",
            "comprobar",
            "comprueba",
            "comprobacion",
        ],
        "permission" | "permiso" => &["permission", "permiso"],
        "reference" | "referencia" => &["reference", "referencia"],
        _ => &[],
    }
}

fn code_key(word: &str) -> &str {
    code_variants(word).first().copied().unwrap_or(word)
}

// Query-time programming vocabulary. Persisted lexemes and automatic hints
// retain their existing normalization; each manual expansion stays bounded.
#[rustfmt::skip]
const MANUAL_CONCEPTS: &[&[&str]] = &[
    &["memory", "memorie", "memoria", "recuerdo"],
    &["request", "solicitud", "solicitude", "peticion"],
    &["worker", "helper", "auxiliar", "trabajador", "auxiliary"],
    &["process", "processe", "proceso"],
    &["capture", "captured", "capturing", "captura", "capturar", "capturado", "capturada", "capturando"],
    &["persist", "persisted", "persisting", "persistence", "persistir", "persistido", "persistiendo", "persistencia"],
    &["atomic", "atomically", "atomicity", "atomico", "atomica", "atomicamente"],
    &["store", "storage", "save", "saving", "guardar", "guardado", "almacenar", "almacenamiento"],
    &["filter", "filtered", "filtering", "filtrar", "filtra", "filtrado", "filtrando"],
    &["secret", "secreto", "secreta"],
    &["visibility", "visible", "visibl", "visibilidad"],
    &["isolate", "isolated", "isolating", "isolation", "aislar", "aislado", "aislando", "aislamiento"],
    &["directory", "directorie", "directorio"],
    &["identity", "identitie", "identidad"],
    &["sibling", "hermano", "hermana"],
    &["rename", "renamed", "renaming", "renombrar", "renombrado", "renombrada"],
    &["preserve", "keep", "keeps", "preserved", "preserving", "conservar", "conservando", "conservacion"],
    &["delete", "deleted", "deleting", "borrada", "eliminar", "eliminado", "eliminada", "eliminando"],
    &["recreate", "recreated", "recreating", "recrea", "recrear", "recreado", "recreada"],
    &["provider", "proveedor"],
    &["classify", "classified", "classifying", "clasificar", "clasifica", "clasificado", "clasificacion"],
    &["expose", "exposed", "exposing", "exposure", "exponer", "expone", "expuesto", "expuesta"],
    &["caller", "llamador"],
    &["reopen", "reopened", "reopening", "reabrir", "reabre", "reabierto"],
    &["current", "vigente"],
    &["private", "privado", "privada"],
    &["channel", "canal"],
    &["pipe", "tuberia"],
    &["auth", "authenticate", "authentication", "authenticated", "authenticating", "autenticar", "autenticacion", "autenticado"],
    &["deliver", "delivery", "entrega", "entregar", "entregado", "entregando"],
    &["credential", "credencial"],
    &["source", "origen", "fuente"],
    &["text", "texto"],
    &["context", "contexto"],
    &["automatic", "automatically", "automatico", "automatica", "auto"],
    &["ack", "acknowledge", "acknowledged", "acknowledging", "acuse", "acusar", "reconocer"],
    &["confirm", "confirmed", "confirming", "confirmar", "confirma", "confirmacion"],
    &["flush", "flushed", "flushing", "vaciar", "vaciado", "vaciando"],
    &["complete", "completed", "completion", "completo", "completa"],
    &["response", "reply", "replie", "respuesta"],
    &["body", "bodie", "cuerpo"],
    &["before", "antes"],
    &["after", "despues", "despue"],
    &["only", "solo", "solamente", "unicamente"],
    &["restart", "restarted", "restarting", "reiniciar", "reinicio", "reiniciado"],
    &["enable", "enabled", "enabling", "habilitar", "habilitado", "habilitando", "habilita"],
    &["idle", "idling", "inactivo", "inactiva", "inactividad"],
    &["stop", "stops", "stopped", "stopping", "detener", "detenido", "parar", "parada"],
    &["explicit", "explicitly", "explicito", "explicita", "explicitamente"],
    &["handle", "handler", "handling", "handled", "handl", "manejar", "gestionar", "gestiona"],
    &["load", "loaded", "loading", "carga", "cargar", "cargado"],
    &["start", "started", "starting", "inicio", "iniciar", "inicia", "arranque", "arrancar"],
    &["run", "running", "execute", "executing", "execution", "ejecutar", "ejecuta", "ejecucion"],
    &["create", "created", "creating", "creation", "crear", "crea", "creado", "creacion"],
    &["update", "updated", "updating", "actualiza", "actualizar", "actualizado", "actualizacion"],
    &["change", "changed", "changing", "cambio", "cambiar", "cambia", "modificado"],
    &["remove", "removed", "removing", "retirar", "quitar", "remocion"],
    &["list", "listing", "listar", "listado", "lista"],
    &["select", "selected", "selection", "seleccionar", "seleccion", "elegido"],
    &["match", "matched", "matching", "coincidencia", "coincidir", "coincide"],
    &["result", "resultado"],
    &["query", "querie", "consulta", "consultar", "consultan"],
    &["rank", "ranking", "ordenar", "puntuacion"],
    &["relevant", "relevance", "relevante", "relevancia"],
    &["recent", "latest", "reciente", "ultimo"],
    &["history", "historial", "historia"],
    &["restore", "restored", "restoring", "restaurar", "recupera", "recuperar", "restauracion"],
    &["archive", "archived", "archiving", "archivar", "archiva", "archivado", "archivada"],
    &["share", "shared", "sharing", "compartir", "compartida", "compartido"],
    &["promote", "promoted", "promotion", "promover", "promocion"],
    &["forget", "forgotten", "olvido"],
    &["correct", "corrected", "correction", "corregir", "correccion", "corregido"],
    &["retain", "retained", "retention", "mantener", "retencion"],
    &["purge", "purged", "purging", "purga", "purgar", "purgado"],
    &["migrate", "migrating", "migration", "migrar", "migracion", "migra"],
    &["connection", "conexion", "conectar"],
    &["table", "tabla"],
    &["row", "fila"],
    &["field", "campo"],
    &["key", "clave"],
    &["value", "valor"],
    &["limit", "limited", "limite", "limitar"],
    &["size", "tamano"],
    &["count", "counter", "contar", "cuenta", "contador"],
    &["time", "tiempo"],
    &["expired", "expire", "expiration", "expires", "expirar", "caducar", "caducidad", "vence"],
    &["timeout", "plazo"],
    &["wait", "waiting", "esperar"],
    &["pending", "pendiente"],
    &["job", "jobs", "tarea", "trabajo"],
    &["queue", "cola"],
    &["claim", "claimed", "reclamar", "reclama"],
    &["lease", "arrendamiento"],
    &["background", "fondo"],
    &["client", "cliente"],
    &["server", "servidor"],
    &["owner", "ownership", "propietario", "propiedad"],
    &["active", "activa", "activo"],
    &["parent", "padre"],
    &["child", "hijo"],
    &["root", "raiz"],
    &["name", "nombre"],
    &["link", "linked", "links", "linking", "relacion", "relacionar", "relacionado"],
    &["edge", "arista"],
    &["node", "nodo"],
    &["graph", "grafo"],
    &["dependency", "dependencie", "dependencia"],
    &["cycle", "ciclo"],
    &["command", "comando"],
    &["argument", "argumento"],
    &["input", "entrada"],
    &["output", "salida"],
    &["message", "mensaje"],
    &["prompt", "instruccion"],
    &["content", "contenido"],
    &["summary", "summarie", "resumen"],
    &["detail", "detalle"],
    &["inject", "injection", "inyectar", "inyeccion", "inyecta"],
    &["reinject", "reinjection", "reinyectar", "reinyeccion", "reinyecta"],
    &["compact", "compaction", "compactar", "compactacion"],
    &["conversation", "conversacion"],
    &["turn", "turno"],
    &["metadata", "metadato"],
    &["redact", "redacted", "redaction", "ocultar", "oculta", "enmascarar", "censurar"],
    &["sensitive", "sensible"],
    &["protect", "protection", "proteger", "proteccion"],
    &["allow", "allowed", "permitir", "permitido"],
    &["deny", "denied", "denegar", "denegado"],
    &["reject", "rejected", "rechazar", "rechaza"],
    &["ignore", "ignored", "ignorar", "ignora"],
    &["exclude", "excluded", "exclusion", "excluir", "excluido"],
    &["duplicate", "duplicated", "duplicado", "duplicada"],
    &["merge", "merging", "combinar", "fusion", "fusionar"],
    &["build", "building", "construir", "construccion", "compilar", "compilacion"],
];

fn variants_for(word: &str, manual: bool) -> &'static [&'static str] {
    if manual
        && let Some(variants) = MANUAL_CONCEPTS
            .iter()
            .copied()
            .find(|variants| variants.contains(&word))
    {
        return variants;
    }
    code_variants(word)
}

fn key_for(word: &str, manual: bool) -> &str {
    variants_for(word, manual).first().copied().unwrap_or(word)
}

fn request_object_end(words: &[&str], mut at: usize, spanish: bool) -> Option<usize> {
    let article = words.get(at).copied()?;
    let valid_article = if spanish {
        matches!(article, "el" | "la" | "un" | "una")
    } else {
        matches!(article, "the" | "a")
    };
    if !valid_article {
        return None;
    }
    at += 1;
    let object = words.get(at).copied()?;
    let valid_object = if spanish {
        matches!(
            object,
            "codigo" | "código" | "funcion" | "función" | "implementacion" | "implementación"
        )
    } else {
        matches!(object, "code" | "function" | "implementation")
    };
    if !valid_object {
        return None;
    }
    at += 1;
    if words.get(at).copied() == Some(if spanish { "que" } else { "that" }) {
        Some(at + 1)
    } else if words.get(at..at + 2)
        == Some(if spanish {
            &["responsable", "de"][..]
        } else {
            &["responsible", "for"][..]
        })
    {
        Some(at + 2)
    } else {
        None
    }
}

fn request_frame_end(words: &[&str]) -> Option<usize> {
    let offset = if words.starts_with(&["before", "making", "a", "change"]) {
        4
    } else if words.starts_with(&["antes", "de", "hacer", "un", "cambio"]) {
        5
    } else {
        0
    };
    let words = &words[offset..];
    let english_edit = if words.starts_with(&["i", "would", "like", "to"]) {
        Some(4)
    } else if words.starts_with(&["i", "want", "to"]) || words.starts_with(&["i", "need", "to"]) {
        Some(3)
    } else {
        None
    };
    if let Some(at) = english_edit {
        if matches!(words.get(at).copied(), Some("update" | "change" | "modify")) {
            return request_object_end(words, at + 1, false).map(|end| offset + end);
        }
        if matches!(words.get(at).copied(), Some("understand" | "see" | "know"))
            && words.get(at + 1).copied() == Some("where")
        {
            return Some(offset + at + 2);
        }
    }
    if matches!(words.first().copied(), Some("quiero" | "necesito")) {
        if matches!(
            words.get(1).copied(),
            Some("actualizar" | "cambiar" | "modificar")
        ) {
            return request_object_end(words, 2, true).map(|end| offset + end);
        }
        if matches!(words.get(1).copied(), Some("entender" | "conocer" | "ver"))
            && matches!(words.get(2).copied(), Some("donde" | "dónde"))
        {
            return Some(offset + 3);
        }
    }
    let mut at = usize::from(words.first().copied() == Some("please"));
    if words.get(at..at + 2) == Some(&["help", "me"][..]) {
        at += 2;
    }
    if matches!(words.get(at).copied(), Some("find" | "locate" | "show")) {
        return request_object_end(words, at + 1, false).map(|end| offset + end);
    }
    let at = if words.starts_with(&["ayudame", "a"]) || words.starts_with(&["ayúdame", "a"]) {
        2
    } else {
        0
    };
    if matches!(
        words.get(at).copied(),
        Some("localiza" | "encontrar" | "encuentra" | "muestra")
    ) {
        return request_object_end(words, at + 1, true).map(|end| offset + end);
    }
    None
}

fn request_constraint(words: &[&str]) -> bool {
    let preservation = if words.starts_with(&["without", "changing"])
        || words.starts_with(&["while", "preserving"])
    {
        Some(&words[2..])
    } else {
        None
    };
    if let Some(rest) = preservation {
        let rest = rest.strip_prefix(&["the"]).unwrap_or(rest);
        if matches!(
            rest,
            ["existing", "callers"] | ["public", "behavior"] | ["public", "interface"] | ["api"]
        ) {
            return true;
        }
    }
    let spanish = if words.starts_with(&["sin", "cambiar"]) {
        Some(&words[2..])
    } else if words.first().copied() == Some("conservando") {
        Some(&words[1..])
    } else {
        None
    };
    if let Some(rest) = spanish {
        let rest = if matches!(rest.first().copied(), Some("los" | "las" | "el" | "la")) {
            &rest[1..]
        } else {
            rest
        };
        if matches!(
            rest,
            ["llamadores", "existentes"]
                | ["comportamiento", "publico" | "público"]
                | ["interfaz", "publica" | "pública"]
        ) {
            return true;
        }
    }
    if matches!(
        words,
        [
            "so",
            "i",
            "can",
            "check" | "review" | "understand",
            "its" | "the",
            "behavior" | "implementation"
        ] | [
            "para",
            "poder",
            "revisar" | "comprobar" | "entender",
            "su",
            "comportamiento" | "implementacion" | "implementación"
        ]
    ) {
        return true;
    }
    if let [
        "before",
        "modifying" | "changing" | "updating",
        "that",
        "part" | "piece",
        rest @ ..,
    ] = words
    {
        return rest.is_empty() || matches!(rest, ["of", "the", "application" | "code" | "system"]);
    }
    if let [
        "antes",
        "de",
        "modificar" | "cambiar" | "actualizar",
        "esa",
        "parte",
        rest @ ..,
    ] = words
    {
        return rest.is_empty() || matches!(rest, ["de", "la", "aplicacion" | "aplicación"]);
    }
    false
}

fn task_request_subject(query: &str) -> Option<String> {
    // A finite request grammar, not a stopword list for real code operations.
    // Ambiguous/large requests keep the original lexical selection semantics.
    if query.len() > 4096 || query.chars().any(char::is_control) {
        return None;
    }
    let chunks: Vec<_> = query
        .split_whitespace()
        .take(MAX_REQUEST_WORDS + 1)
        .collect();
    if chunks.len() > MAX_REQUEST_WORDS {
        return None;
    }
    let normalized: Vec<_> = chunks
        .iter()
        .map(|chunk| {
            chunk
                .trim_matches(|ch: char| !ch.is_alphanumeric())
                .to_lowercase()
        })
        .collect();
    let words: Vec<_> = normalized.iter().map(String::as_str).collect();
    let start = request_frame_end(&words)?;
    if start >= chunks.len() || start > MAX_REQUEST_FRAME_WORDS {
        return None;
    }
    let mut end = chunks.len();
    for index in start.max(end.saturating_sub(MAX_REQUEST_FRAME_WORDS))..end {
        if request_constraint(&words[index..]) {
            end = index;
            break;
        }
    }
    if start == end
        || words[start..end]
            .iter()
            .any(|word| matches!(*word, "not" | "no" | "without" | "sin" | "never" | "nunca"))
    {
        return None;
    }
    Some(chunks[start..end].join(" "))
}

fn task_request_words(query: &str) -> String {
    let mut chunks: Vec<_> = query.split_whitespace().collect();
    let normalized: Vec<_> = chunks
        .iter()
        .map(|chunk| {
            chunk
                .trim_matches(|ch: char| !ch.is_alphanumeric())
                .to_lowercase()
        })
        .collect();
    for (index, word) in normalized.iter().enumerate().take(8) {
        if !matches!(word.as_str(), "code" | "codigo" | "código") {
            continue;
        }
        // Only a leading request frame makes "code" a description of what is
        // requested. An earlier content word ("parse code that ...") prevents
        // this rule; bare programming domains remain searchable content.
        let prefix = &normalized[..index];
        if !prefix.iter().all(|word| {
            matches!(
                word.as_str(),
                "which"
                    | "what"
                    | "where"
                    | "is"
                    | "are"
                    | "the"
                    | "please"
                    | "find"
                    | "show"
                    | "locate"
                    | "tell"
                    | "me"
                    | "can"
                    | "could"
                    | "you"
                    | "que"
                    | "qué"
                    | "cual"
                    | "cuál"
                    | "donde"
                    | "dónde"
                    | "esta"
                    | "está"
                    | "el"
                    | "la"
                    | "muestra"
                    | "mostrar"
                    | "encuentra"
                    | "localiza"
                    | "puedes"
                    | "por"
                    | "favor"
            )
        }) {
            continue;
        }
        let question = prefix.last().is_some_and(|word| {
            matches!(
                word.as_str(),
                "which" | "what" | "que" | "qué" | "cual" | "cuál"
            )
        });
        let relative = normalized
            .get(index + 1)
            .is_some_and(|word| matches!(word.as_str(), "that" | "que"));
        if question || relative {
            chunks[index] = "";
            break;
        }
    }
    chunks.join(" ")
}

fn task_terms(query: &str) -> Vec<String> {
    task_terms_for(query, false)
}

fn task_terms_for(query: &str, manual: bool) -> Vec<String> {
    let counts = listing_counts(query);
    let subject = task_request_subject(query);
    terms(&task_request_words(subject.as_deref().unwrap_or(query)))
        .into_iter()
        .filter(|word| !counts.contains(word))
        .filter(|word| {
            !matches!(
                word.as_str(),
                "where"
                    | "when"
                    | "why"
                    | "can"
                    | "could"
                    | "would"
                    | "should"
                    | "find"
                    | "locate"
                    | "show"
                    | "explain"
                    | "tell"
                    | "does"
                    | "function"
                    | "donde"
                    | "cuando"
                    | "puedo"
                    | "podria"
                    | "podrias"
                    | "muestra"
                    | "mostrar"
                    | "explica"
                    | "explicar"
                    | "encuentro"
                    | "encontrar"
                    | "localiza"
                    | "localizar"
                    | "ver"
                    | "funcion"
            )
        })
        .map(|word| key_for(&word, manual).to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn ensure_cache(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS codebase_context_state(
            project_id TEXT PRIMARY KEY REFERENCES codebase_state(project_id) ON DELETE CASCADE,
            version INTEGER NOT NULL,generation INTEGER NOT NULL,truncated INTEGER NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS codebase_fts USING fts5(
            project_id UNINDEXED,path UNINDEXED,ordinal UNINDEXED,
            name_terms,qualified_terms,path_terms,tokenize='unicode61 remove_diacritics 2');
         CREATE TABLE IF NOT EXISTS codebase_fts_rows(
            project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,path TEXT NOT NULL,
            document_id INTEGER NOT NULL UNIQUE,PRIMARY KEY(project_id,path,document_id)) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS codebase_fts_counts(
            project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
            generation INTEGER NOT NULL,documents INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS codebase_context_rebuild(
            project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
            job_id TEXT NOT NULL,generation INTEGER NOT NULL,phase INTEGER NOT NULL,
            row_cursor INTEGER NOT NULL,path_cursor TEXT NOT NULL,ordinal_cursor INTEGER NOT NULL,
            documents INTEGER NOT NULL,total INTEGER NOT NULL,truncated INTEGER NOT NULL);
         CREATE TRIGGER IF NOT EXISTS codebase_context_state_delete AFTER DELETE ON codebase_context_state
         BEGIN DELETE FROM codebase_fts WHERE project_id=old.project_id;
            DELETE FROM codebase_fts_rows WHERE project_id=old.project_id;
            DELETE FROM codebase_fts_counts WHERE project_id=old.project_id;
            DELETE FROM codebase_context_rebuild WHERE project_id=old.project_id; END;
         CREATE TRIGGER IF NOT EXISTS codebase_context_rebuild_delete AFTER DELETE ON codebase_context_state
         BEGIN DELETE FROM codebase_context_rebuild WHERE project_id=old.project_id;
            DELETE FROM codebase_fts_rows WHERE project_id=old.project_id;
            DELETE FROM codebase_fts_counts WHERE project_id=old.project_id; END;",
    )?;
    Ok(())
}

pub(super) fn needs_rebuild(conn: &Connection, scope: &Scope) -> Result<bool> {
    for table in [
        "codebase_context_state",
        "codebase_fts",
        "codebase_fts_rows",
        "codebase_fts_counts",
    ] {
        if !exists(conn, table)? {
            return Ok(true);
        }
    }
    let valid: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codebase_context_state c JOIN codebase_fts_counts n
         ON n.project_id=c.project_id AND n.generation=c.generation WHERE c.project_id=? AND c.version=?)",
        params![scope.id(), VERSION], |row| row.get(0),
    )?;
    let rebuilding = exists(conn, "codebase_context_rebuild")?
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM codebase_context_rebuild WHERE project_id=?)",
            [scope.id()],
            |row| row.get::<_, bool>(0),
        )?;
    Ok(!valid || rebuilding)
}

pub(super) fn compatible(conn: &Connection, scope: &Scope, generation: i64) -> Result<bool> {
    if needs_rebuild(conn, scope)? {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_context_state WHERE project_id=? AND version=? AND generation=?)",
        params![scope.id(), VERSION, generation], |row| row.get(0))?)
}

pub(super) fn rebuild_pending(
    conn: &Connection,
    scope: &Scope,
    job_id: &str,
    generation: i64,
) -> Result<bool> {
    if !exists(conn, "codebase_context_rebuild")? || !exists(conn, "codebase_context_state")? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codebase_context_rebuild r
         JOIN codebase_context_state c ON c.project_id=r.project_id AND c.generation=r.generation
         WHERE r.project_id=?1 AND r.job_id=?2 AND r.generation=?3 AND c.version=?4)",
        params![scope.id(), job_id, generation, -VERSION],
        |row| row.get(0),
    )?)
}

// The incremental caller owns the transaction, lifecycle ticket and job stamp.
// Keep the cache incompatible throughout cleanup and fill, including restarts.
pub(super) fn begin_rebuild(
    conn: &Connection,
    scope: &Scope,
    job_id: &str,
    generation: i64,
) -> Result<()> {
    ensure_cache(conn)?;
    if rebuild_pending(conn, scope, job_id, generation)? {
        return Ok(());
    }
    let total: i64 = conn.query_row("SELECT (SELECT COUNT(*) FROM codebase_files WHERE project_id=?1)+(SELECT COUNT(*) FROM codebase_symbols WHERE project_id=?1)",
        [scope.id()], |row| row.get(0))?;
    conn.execute("INSERT INTO codebase_context_rebuild VALUES(?,?,?,0,?,'',-2,0,?,?)
        ON CONFLICT(project_id) DO UPDATE SET job_id=excluded.job_id,generation=excluded.generation,phase=0,
        row_cursor=excluded.row_cursor,path_cursor='',ordinal_cursor=-2,documents=0,total=excluded.total,truncated=excluded.truncated",
        params![scope.id(), job_id, generation, i64::MIN, total.min(MAX_DOCUMENTS as i64), total > MAX_DOCUMENTS as i64])?;
    // A negative version pins the cursor's target format while keeping every
    // read incompatible; legacy zero/other-format cursors restart cleanup.
    conn.execute(
        "INSERT INTO codebase_context_state VALUES(?,?,?,0) ON CONFLICT(project_id)
         DO UPDATE SET version=excluded.version,generation=excluded.generation,truncated=0",
        params![scope.id(), -VERSION, generation],
    )?;
    Ok(())
}

pub(super) struct RebuildProgress {
    pub complete: bool,
    pub completed: usize,
    pub total: usize,
}

struct RebuildCursor {
    phase: i64,
    row_cursor: i64,
    path_cursor: String,
    ordinal_cursor: i64,
    documents: i64,
    total: i64,
    truncated: bool,
}

pub(super) fn rebuild_batch(
    conn: &Connection,
    scope: &Scope,
    job_id: &str,
    generation: i64,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<RebuildProgress> {
    if !(1..=256).contains(&limit) {
        return Err(MemoryError::InvalidInput(
            "Invalid code context rebuild batch.",
        ));
    }
    if cancelled() {
        return Err(MemoryError::Conflict);
    }
    let marker: Option<RebuildCursor> = conn.query_row(
        "SELECT r.phase,r.row_cursor,r.path_cursor,r.ordinal_cursor,r.documents,r.total,r.truncated
         FROM codebase_context_rebuild r JOIN codebase_context_state c
         ON c.project_id=r.project_id AND c.generation=r.generation
         WHERE r.project_id=?1 AND r.job_id=?2 AND r.generation=?3 AND c.version=?4", params![scope.id(), job_id, generation, -VERSION],
        |row| Ok(RebuildCursor { phase: row.get(0)?, row_cursor: row.get(1)?, path_cursor: row.get(2)?,
            ordinal_cursor: row.get(3)?, documents: row.get(4)?, total: row.get(5)?, truncated: row.get(6)? }),
    ).optional()?;
    let Some(RebuildCursor {
        mut phase,
        mut row_cursor,
        mut path_cursor,
        mut ordinal_cursor,
        mut documents,
        total,
        mut truncated,
    }) = marker
    else {
        return Err(MemoryError::Conflict);
    };
    if documents < 0 || total < documents || total > MAX_DOCUMENTS as i64 {
        return Err(MemoryError::Storage);
    }
    if phase == 0 {
        // Limit rows visited, not just rows matched: another project's large
        // posting set must not turn one scoped cleanup batch into a full scan.
        let rows = conn
            .prepare(
                "SELECT rowid,project_id FROM codebase_fts WHERE rowid>? ORDER BY rowid LIMIT ?",
            )?
            .query_map(params![row_cursor, limit as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (id, project) in &rows {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            if project == scope.id() {
                conn.execute(
                    "DELETE FROM codebase_fts WHERE rowid=? AND project_id=?",
                    params![id, scope.id()],
                )?;
            }
            row_cursor = *id;
        }
        if rows.len() < limit {
            phase = 1;
        }
    } else if phase == 1 {
        let ids = conn.prepare("SELECT document_id FROM codebase_fts_rows WHERE project_id=? ORDER BY path,document_id LIMIT ?")?
            .query_map(params![scope.id(), limit as i64], |row| row.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for id in &ids {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            conn.execute(
                "DELETE FROM codebase_fts_rows WHERE project_id=? AND document_id=?",
                params![scope.id(), id],
            )?;
        }
        if ids.len() < limit {
            conn.execute(
                "DELETE FROM codebase_fts_counts WHERE project_id=?",
                [scope.id()],
            )?;
            phase = 2;
        }
    } else if phase == 2 {
        let remaining = (MAX_DOCUMENTS as i64 - documents).max(0) as usize;
        let rows = conn.prepare("SELECT path,ordinal,name,qualified_name FROM (
            SELECT * FROM (SELECT path,-1 AS ordinal,'' AS name,'' AS qualified_name FROM codebase_files
                WHERE project_id=?1 AND path>=?2 AND (path>?2 OR -1>?3) ORDER BY path LIMIT ?4)
            UNION ALL SELECT * FROM (SELECT path,ordinal,name,qualified_name FROM codebase_symbols
                WHERE project_id=?1 AND (path,ordinal)>(?2,?3) ORDER BY path,ordinal LIMIT ?4))
            ORDER BY path,ordinal LIMIT ?4")?
            .query_map(params![scope.id(), path_cursor, ordinal_cursor, limit.min(remaining) as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?))
            })?.collect::<std::result::Result<Vec<_>, _>>()?;
        for (path, ordinal, name, qualified) in &rows {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            let name_terms = terms(name);
            let qualified_terms = terms(qualified);
            let path_terms = terms(path);
            truncated |= [name.len(), qualified.len(), path.len()]
                .into_iter()
                .any(|length| length > 4096)
                || [name_terms.len(), qualified_terms.len(), path_terms.len()]
                    .into_iter()
                    .any(|length| length == MAX_TERMS);
            conn.execute(
                "INSERT INTO codebase_fts VALUES(?,?,?,?,?,?)",
                params![
                    scope.id(),
                    path,
                    (*ordinal >= 0).then_some(*ordinal),
                    name_terms.join(" "),
                    qualified_terms.join(" "),
                    path_terms.join(" ")
                ],
            )?;
            conn.execute(
                "INSERT INTO codebase_fts_rows VALUES(?,?,?)",
                params![scope.id(), path, conn.last_insert_rowid()],
            )?;
            documents += 1;
            path_cursor.clone_from(path);
            ordinal_cursor = *ordinal;
        }
        if rows.len() < limit || documents == total {
            phase = 3;
        }
    } else if phase != 3 {
        return Err(MemoryError::Storage);
    }
    conn.execute("UPDATE codebase_context_rebuild SET phase=?,row_cursor=?,path_cursor=?,ordinal_cursor=?,documents=?,truncated=?
        WHERE project_id=? AND job_id=? AND generation=?", params![phase, row_cursor, path_cursor, ordinal_cursor, documents, truncated, scope.id(), job_id, generation])?;
    Ok(RebuildProgress {
        complete: phase == 3,
        completed: documents as usize,
        total: total as usize,
    })
}

pub(super) fn finish_rebuild(
    conn: &Connection,
    scope: &Scope,
    job_id: &str,
    generation: i64,
) -> Result<()> {
    let marker: Option<(i64, bool)> = conn
        .query_row(
            "SELECT r.documents,r.truncated FROM codebase_context_rebuild r
         JOIN codebase_context_state c ON c.project_id=r.project_id AND c.generation=r.generation
         WHERE r.project_id=?1 AND r.job_id=?2 AND r.generation=?3 AND r.phase=3 AND c.version=?4",
            params![scope.id(), job_id, generation, -VERSION],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((documents, truncated)) = marker else {
        return Err(MemoryError::Conflict);
    };
    conn.execute("INSERT INTO codebase_context_state VALUES(?,?,?,?) ON CONFLICT(project_id)
        DO UPDATE SET version=excluded.version,generation=excluded.generation,truncated=excluded.truncated",
        params![scope.id(), VERSION, generation, truncated])?;
    conn.execute(
        "INSERT INTO codebase_fts_counts VALUES(?,?,?) ON CONFLICT(project_id)
        DO UPDATE SET generation=excluded.generation,documents=excluded.documents",
        params![scope.id(), generation, documents],
    )?;
    conn.execute(
        "DELETE FROM codebase_context_rebuild WHERE project_id=? AND job_id=? AND generation=?",
        params![scope.id(), job_id, generation],
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn publish(conn: &Connection, scope: &Scope, generation: i64) -> Result<()> {
    ensure_cache(conn)?;
    for table in [
        "codebase_fts_rows",
        "codebase_fts_counts",
        "codebase_context_rebuild",
    ] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE project_id=?"),
            [scope.id()],
        )?;
    }
    conn.execute("DELETE FROM codebase_fts WHERE project_id=?", [scope.id()])?;
    let mut source = conn.prepare(
        "SELECT path,NULL AS ordinal,'' AS name,'' AS qualified_name FROM codebase_files WHERE project_id=?1
         UNION ALL SELECT path,ordinal,name,qualified_name FROM codebase_symbols WHERE project_id=?1
         ORDER BY path,ordinal LIMIT ?2",
    )?;
    let rows = source.query_map(params![scope.id(), (MAX_DOCUMENTS + 1) as i64], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut insert = conn.prepare("INSERT INTO codebase_fts VALUES(?,?,?,?,?,?)")?;
    let mut truncated = false;
    let mut documents = 0i64;
    for (count, row) in rows.enumerate() {
        if count == MAX_DOCUMENTS {
            truncated = true;
            break;
        }
        let (path, ordinal, name, qualified) = row?;
        let name_terms = terms(&name);
        let qualified_terms = terms(&qualified);
        let path_terms = terms(&path);
        truncated |= [name.len(), qualified.len(), path.len()]
            .into_iter()
            .any(|length| length > 4096)
            || [name_terms.len(), qualified_terms.len(), path_terms.len()]
                .into_iter()
                .any(|length| length == 32);
        insert.execute(params![
            scope.id(),
            path,
            ordinal,
            name_terms.join(" "),
            qualified_terms.join(" "),
            path_terms.join(" ")
        ])?;
        conn.execute(
            "INSERT INTO codebase_fts_rows VALUES(?,?,?)",
            params![scope.id(), path, conn.last_insert_rowid()],
        )?;
        documents += 1;
    }
    conn.execute(
        "INSERT INTO codebase_context_state VALUES(?,?,?,?) ON CONFLICT(project_id)
         DO UPDATE SET version=excluded.version,generation=excluded.generation,truncated=excluded.truncated",
        params![scope.id(), VERSION, generation, truncated],
    )?;
    conn.execute(
        "INSERT INTO codebase_fts_counts VALUES(?,?,?) ON CONFLICT(project_id)
        DO UPDATE SET generation=excluded.generation,documents=excluded.documents",
        params![scope.id(), generation, documents],
    )?;
    Ok(())
}

pub(super) fn purge(conn: &Connection, scope: &Scope) -> Result<BTreeMap<String, i64>> {
    let mut counts = BTreeMap::new();
    if !exists(conn, "codebase_fts")?
        || !exists(conn, "codebase_fts_rows")?
        || !exists(conn, "codebase_fts_counts")?
        || !exists(conn, "codebase_context_rebuild")?
    {
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS codebase_context_state_delete;
            DROP TRIGGER IF EXISTS codebase_context_rebuild_delete;",
        )?;
    }
    for table in [
        "codebase_fts",
        "codebase_fts_rows",
        "codebase_fts_counts",
        "codebase_context_rebuild",
        "codebase_context_state",
    ] {
        if exists(conn, table)? {
            counts.insert(
                table.into(),
                conn.execute(
                    &format!("DELETE FROM {table} WHERE project_id=?"),
                    [scope.id()],
                )? as i64,
            );
        }
    }
    Ok(counts)
}

/// Maintain file documents without scanning the virtual table for every path.
pub(super) fn publish_delta(
    conn: &Connection,
    scope: &Scope,
    generation: i64,
    paths: &BTreeSet<String>,
) -> Result<()> {
    // A legacy or incomplete cache is repaired by the bounded metadata-only
    // job, never by a full FTS rebuild inside one graph publication batch.
    if needs_rebuild(conn, scope)? {
        return Ok(());
    }
    let state: Option<(i64, bool)> = conn
        .query_row(
            "SELECT generation,truncated FROM codebase_context_state WHERE project_id=?",
            [scope.id()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let mapped: Option<(i64, i64)> = conn
        .query_row(
            "SELECT generation,documents FROM codebase_fts_counts WHERE project_id=?",
            [scope.id()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let mut documents = match mapped {
        Some((mapped_generation, documents))
            if Some(mapped_generation) == state.as_ref().map(|value| value.0) =>
        {
            documents
        }
        _ => return Err(MemoryError::Conflict),
    };
    let mut truncated = state.is_some_and(|value| value.1);
    for path in paths {
        let ids = conn
            .prepare("SELECT document_id FROM codebase_fts_rows WHERE project_id=? AND path=?")?
            .query_map(params![scope.id(), path], |row| row.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for id in &ids {
            conn.execute("DELETE FROM codebase_fts WHERE rowid=?", [id])?;
        }
        conn.execute(
            "DELETE FROM codebase_fts_rows WHERE project_id=? AND path=?",
            params![scope.id(), path],
        )?;
        documents -= ids.len() as i64;
        let rows=conn.prepare("SELECT path,NULL AS ordinal,'' AS name,'' AS qualified_name FROM codebase_files WHERE project_id=?1 AND path=?2
          UNION ALL SELECT path,ordinal,name,qualified_name FROM codebase_symbols WHERE project_id=?1 AND path=?2")?.query_map(params![scope.id(),path],|row|Ok((row.get::<_,String>(0)?,row.get::<_,Option<i64>>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
        for (path, ordinal, name, qualified) in rows {
            if documents as usize >= MAX_DOCUMENTS {
                truncated = true;
                break;
            }
            let name_terms = terms(&name);
            let qualified_terms = terms(&qualified);
            let path_terms = terms(&path);
            truncated |= [name.len(), qualified.len(), path.len()]
                .into_iter()
                .any(|length| length > 4096)
                || [name_terms.len(), qualified_terms.len(), path_terms.len()]
                    .into_iter()
                    .any(|length| length == 32);
            conn.execute(
                "INSERT INTO codebase_fts VALUES(?,?,?,?,?,?)",
                params![
                    scope.id(),
                    path,
                    ordinal,
                    name_terms.join(" "),
                    qualified_terms.join(" "),
                    path_terms.join(" ")
                ],
            )?;
            conn.execute(
                "INSERT INTO codebase_fts_rows VALUES(?,?,?)",
                params![scope.id(), path, conn.last_insert_rowid()],
            )?;
            documents += 1;
        }
    }
    conn.execute("INSERT INTO codebase_context_state VALUES(?,?,?,?) ON CONFLICT(project_id) DO UPDATE SET version=excluded.version,generation=excluded.generation,truncated=excluded.truncated",params![scope.id(),VERSION,generation,truncated])?;
    conn.execute("INSERT INTO codebase_fts_counts VALUES(?,?,?) ON CONFLICT(project_id) DO UPDATE SET generation=excluded.generation,documents=excluded.documents",params![scope.id(),generation,documents])?;
    Ok(())
}

#[derive(Clone)]
enum GraphSeed {
    File,
    Symbols(BTreeSet<i64>),
}

impl GraphSeed {
    fn from_ordinal(ordinal: Option<i64>) -> Self {
        ordinal.map_or(Self::File, |ordinal| {
            Self::Symbols(BTreeSet::from([ordinal]))
        })
    }

    fn include(&mut self, other: &Self) {
        match (&mut *self, other) {
            (Self::File, _) => {}
            (_, Self::File) => *self = Self::File,
            (Self::Symbols(selected), Self::Symbols(other)) => {
                selected.extend(other.iter().copied());
            }
        }
    }

    fn edges_sql(&self) -> Option<String> {
        let Self::Symbols(ordinals) = self else {
            return Some(CONTEXT_EDGES_SQL.to_owned());
        };
        if ordinals.is_empty() {
            return None;
        }
        // Only placeholder numbers enter SQL. The bounded ordinal set is bound
        // separately, inside both indexed branches before ordering and LIMIT.
        let placeholders = (4..ordinals.len() + 4)
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(",");
        Some(
            CONTEXT_EDGES_SQL
                .replace(
                    "source_path=?2 AND",
                    &format!("source_path=?2 AND source_ordinal IN ({placeholders}) AND"),
                )
                .replace(
                    "target_path=?2 AND",
                    &format!("target_path=?2 AND target_ordinal IN ({placeholders}) AND"),
                ),
        )
    }

    fn edge_parameters(&self, scope: &Scope, path: &str, limit: usize) -> Vec<SqlValue> {
        let mut parameters = vec![
            SqlValue::Text(scope.id().to_owned()),
            SqlValue::Text(path.to_owned()),
            SqlValue::Integer(limit as i64),
        ];
        if let Self::Symbols(ordinals) = self {
            parameters.extend(ordinals.iter().copied().map(SqlValue::Integer));
        }
        parameters
    }
}

struct Candidate {
    row: Value,
    tier: u8,
    evidence: usize,
    lexical_rank: f64,
    memory_refs: BTreeMap<String, Value>,
    graph_seed: GraphSeed,
}

struct FileEvidence {
    matched: BTreeSet<String>,
    ordinals: BTreeSet<i64>,
    lexical_rank: f64,
}

fn declaration_only(row: &Value) -> bool {
    matches!(row["kind"].as_str(), Some("module" | "import"))
}

fn file_row(path: &str) -> Value {
    json!({"path":path,"name":null,"qualified_name":null,"kind":"file",
        "signature":null,"start_line":null,"end_line":null})
}

fn symbol(
    conn: &Connection,
    scope: &Scope,
    path: &str,
    ordinal: Option<i64>,
) -> Result<Option<Value>> {
    let row = conn
        .query_row(
            "SELECT name,qualified_name,kind,signature,start_line,end_line FROM codebase_symbols
             WHERE project_id=? AND path=? AND (?3 IS NULL OR ordinal=?3)
             ORDER BY start_line,ordinal LIMIT 1",
            params![scope.id(), path, ordinal],
            |row| {
                Ok(json!({"path":path,"name":row.get::<_,String>(0)?,
                    "qualified_name":row.get::<_,String>(1)?,"kind":row.get::<_,String>(2)?,
                    "signature":row.get::<_,String>(3)?,"start_line":row.get::<_,i64>(4)?,
                    "end_line":row.get::<_,i64>(5)?}))
            },
        )
        .optional()?;
    if row.is_some() {
        return Ok(row);
    }
    if ordinal.is_some() {
        return Ok(None);
    }
    let found: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codebase_files WHERE project_id=? AND path=?)",
        params![scope.id(), path],
        |row| row.get(0),
    )?;
    Ok(found.then(|| file_row(path)))
}

fn add(
    candidates: &mut BTreeMap<String, Candidate>,
    mut row: Value,
    tier: u8,
    evidence: usize,
    lexical_rank: f64,
    mut graph_seed: GraphSeed,
) {
    let path = row["path"].as_str().unwrap_or("").to_owned();
    if let Some(previous) = candidates.get_mut(&path) {
        // Output remains one row per file. Keep the graph evidence of every
        // selected symbol even when another row in that file ranks first.
        previous.graph_seed.include(&graph_seed);
        graph_seed = previous.graph_seed.clone();
        let preference = previous
            .tier
            .cmp(&tier)
            .then_with(|| evidence.cmp(&previous.evidence))
            .then_with(|| declaration_only(&previous.row).cmp(&declaration_only(&row)))
            .then_with(|| previous.lexical_rank.total_cmp(&lexical_rank));
        if preference.is_le() {
            return;
        }
    }
    row["memory_refs"] = json!([]);
    let memory_refs = candidates
        .remove(&path)
        .map(|previous| previous.memory_refs)
        .unwrap_or_default();
    candidates.insert(
        path,
        Candidate {
            row,
            tier,
            evidence,
            lexical_rank,
            memory_refs,
            graph_seed,
        },
    );
}

fn order(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    a.tier
        .cmp(&b.tier)
        .then_with(|| b.evidence.cmp(&a.evidence))
        .then_with(|| b.memory_refs.len().cmp(&a.memory_refs.len()))
        .then_with(|| declaration_only(&a.row).cmp(&declaration_only(&b.row)))
        .then_with(|| a.lexical_rank.total_cmp(&b.lexical_rank))
        .then_with(|| a.row["path"].as_str().cmp(&b.row["path"].as_str()))
}

pub(super) fn query_path(query: &str) -> &str {
    query
        .split_once("#/")
        .filter(|(path, _)| path.ends_with(".json"))
        .map_or(query, |(path, _)| path)
}

pub(super) fn context(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    limit: usize,
    allowed: &dyn Fn(&str) -> bool,
) -> Result<Value> {
    select_context(conn, scope, query, limit, allowed, false)
}

pub(super) fn automatic_hints(
    conn: &Connection,
    scope: &Scope,
    prompt: &str,
    limit: usize,
) -> Result<Vec<Value>> {
    if prompt.len() > 4096 || !(1..=3).contains(&limit) {
        return Ok(Vec::new());
    }
    let query = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() || query.chars().any(char::is_control) {
        return Ok(Vec::new());
    }
    let selected = select_context(conn, scope, &query, limit, &|_| true, true)?;
    Ok(selected["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            json!({"path":row["path"],"symbol":row["qualified_name"].as_str().or(row["name"].as_str()),
                "reason":row["reason"],"confidence":"high"})
        })
        .collect())
}

fn select_context(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    limit: usize,
    allowed: &dyn Fn(&str) -> bool,
    automatic: bool,
) -> Result<Value> {
    if query.trim().is_empty()
        || query.len() > 4096
        || query.chars().any(char::is_control)
        || !(1..=15).contains(&limit)
    {
        return Err(MemoryError::InvalidInput("Invalid code context arguments."));
    }
    let missing = || {
        json!({"state":"needs_reindex","reason":"context_index_missing","results":[],
            "truncated":false,"analyzed_files":0,"examined_candidates":0,"examined_edges":0})
    };
    if !exists(conn, "codebase_context_state")? || !exists(conn, "codebase_fts")? {
        return Ok(missing());
    }
    let state: Option<(i64, i64, bool)> = conn
        .query_row(
            "SELECT c.version,c.generation,c.truncated FROM codebase_context_state c
             JOIN codebase_state s ON s.project_id=c.project_id AND s.generation=c.generation
             WHERE c.project_id=?",
            [scope.id()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((VERSION, generation, mut truncated)) = state else {
        return Ok(missing());
    };
    if automatic && truncated {
        return Ok(missing());
    }
    let mut candidates = BTreeMap::new();
    let mut examined = 0;
    let mut exact_queries = vec![query.to_owned()];
    // A task can name a symbol or path inside prose in either delivery mode.
    // Keep these exact anchors separate from lexical coverage of the whole task.
    for token in query.split(|ch: char| !ch.is_alphanumeric() && !"_:/\\.-#~".contains(ch)) {
        let path = query_path(token);
        let token = if path.len() != token.len() {
            format!("{}{}", path.replace('\\', "/"), &token[path.len()..])
        } else {
            token.trim_end_matches(['.', ':']).replace('\\', "/")
        };
        let path = query_path(&token);
        if path.starts_with('/')
            || path.split('/').any(|part| part == "..")
            || path.as_bytes().get(1) == Some(&b':') && path.as_bytes().get(2) != Some(&b':')
        {
            return Ok(missing());
        }
        let token = token.strip_prefix("./").unwrap_or(&token).to_owned();
        if !(3..=256).contains(&token.len())
            || !token.chars().any(|ch| "_:/.".contains(ch))
                && !(token.chars().any(char::is_uppercase) && token.chars().any(char::is_lowercase))
                && !(token.chars().any(char::is_alphabetic)
                    && token.chars().any(|ch| ch.is_ascii_digit()))
            || exact_queries.contains(&token)
        {
            continue;
        }
        exact_queries.push(token);
        if exact_queries.len() == 9 {
            break;
        }
    }
    let exact_sql = "SELECT path,ordinal,MIN(tier) FROM (
           SELECT path,ordinal,0 AS tier,start_line FROM (
             SELECT path,ordinal,start_line FROM codebase_symbols INDEXED BY codebase_symbol_name
             WHERE project_id=?1 AND name=?2 LIMIT ?3)
           UNION ALL SELECT path,ordinal,0,start_line FROM (
             SELECT path,ordinal,start_line FROM codebase_symbols INDEXED BY codebase_symbol_qualified
             WHERE project_id=?1 AND qualified_name=?2 LIMIT ?3)
           UNION ALL SELECT path,ordinal,1,start_line FROM (
             SELECT path,ordinal,start_line FROM codebase_symbols
             WHERE project_id=?1 AND path=?2 LIMIT ?3))
         GROUP BY path,ordinal,start_line ORDER BY 3,path,start_line,ordinal LIMIT ?3";
    let mut exact = conn.prepare(exact_sql)?;
    for exact_query in exact_queries {
        let remaining = MAX_CANDIDATES.saturating_sub(examined);
        let rows = exact.query_map(
            params![scope.id(), exact_query, (remaining + 1) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, u8>(2)?,
                ))
            },
        )?;
        for (count, row) in rows.enumerate() {
            if count == remaining {
                truncated = true;
                break;
            }
            examined += 1;
            let (path, ordinal, tier) = row?;
            if allowed(&path)
                && let Some(mut row) = symbol(conn, scope, &path, Some(ordinal))?
            {
                if automatic && tier == 1 {
                    row = file_row(&path);
                }
                row["reason"] = json!(if tier == 0 {
                    "exact_match"
                } else {
                    "exact_path"
                });
                row["matched_terms"] = json!([]);
                add(
                    &mut candidates,
                    row,
                    tier,
                    1000,
                    0.0,
                    if tier == 0 {
                        GraphSeed::from_ordinal(Some(ordinal))
                    } else {
                        GraphSeed::File
                    },
                );
            }
        }
        if allowed(&exact_query)
            && let Some(mut row) = symbol(conn, scope, &exact_query, None)?
        {
            if automatic {
                row = file_row(&exact_query);
            }
            row["reason"] = json!("exact_path");
            row["matched_terms"] = json!([]);
            add(&mut candidates, row, 1, 1000, 0.0, GraphSeed::File);
        }
    }
    let query_terms = if automatic {
        task_terms(query)
    } else {
        task_terms_for(query, true)
    };
    let mut file_evidence: BTreeMap<String, FileEvidence> = BTreeMap::new();
    let qualifiers: Vec<_> = query_terms
        .iter()
        .filter(|term| numeric(term) || mixed_identifier(term))
        .collect();
    let textual: Vec<_> = query_terms.iter().filter(|term| !numeric(term)).collect();
    // An exact technical anchor is sufficient evidence. Generic words split
    // from that anchor must not add unrelated sibling symbols as task matches.
    if candidates.is_empty() && !textual.is_empty() {
        let mut expression = textual
            .iter()
            .flat_map(|term| {
                let variants = variants_for(term, !automatic);
                if variants.is_empty() {
                    vec![format!("\"{}\"", term.replace('"', "\"\""))]
                } else {
                    variants
                        .iter()
                        .take(MAX_CODE_VARIANTS)
                        .map(|variant| format!("\"{variant}\""))
                        .collect()
                }
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        for qualifier in qualifiers {
            // Identifier segments constrain the posting set before ranking;
            // placing them in the broad OR would still discard specificity.
            expression = format!("({expression}) AND \"{qualifier}\"");
        }
        // shortcut: automatic FTS samples 128 hits to bound hook latency, revisit if ranked postings become available.
        let fts_sql = if automatic {
            "SELECT f.path,f.ordinal,f.name_terms,f.qualified_terms,f.path_terms,bm25(codebase_fts)
             FROM codebase_fts f JOIN codebase_files c ON c.project_id=f.project_id AND c.path=f.path
             WHERE codebase_fts MATCH ?1 AND f.project_id=?2 LIMIT ?3"
        } else {
            "SELECT f.path,f.ordinal,f.name_terms,f.qualified_terms,f.path_terms,bm25(codebase_fts)
             FROM codebase_fts f JOIN codebase_files c ON c.project_id=f.project_id AND c.path=f.path
             WHERE codebase_fts MATCH ?1 AND f.project_id=?2
             ORDER BY bm25(codebase_fts),f.path,f.ordinal LIMIT ?3"
        };
        let mut statement = conn.prepare(fts_sql)?;
        let rows = statement.query_map(
            params![expression, scope.id(), (MAX_CANDIDATES + 1) as i64],
            |row| {
                let name_terms = row.get::<_, String>(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    format!(
                        "{} {} {}",
                        name_terms,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?
                    ),
                    row.get::<_, f64>(5)?,
                    name_terms,
                ))
            },
        )?;
        for (count, row) in rows.enumerate() {
            if count == MAX_CANDIDATES {
                truncated = true;
                break;
            }
            examined += 1;
            let (path, ordinal, indexed, rank, name_terms) = row?;
            let indexed: BTreeSet<_> = indexed
                .split_whitespace()
                .map(|word| key_for(word, !automatic))
                .collect();
            let matched: Vec<_> = query_terms
                .iter()
                .filter(|term| indexed.contains(term.as_str()))
                .cloned()
                .collect();
            if !automatic && !matched.is_empty() {
                // The public result is one file, even when separate symbols
                // supply its concepts. Reuse only these bounded FTS hits.
                let evidence = file_evidence
                    .entry(path.clone())
                    .or_insert_with(|| FileEvidence {
                        matched: BTreeSet::new(),
                        ordinals: BTreeSet::new(),
                        lexical_rank: rank,
                    });
                evidence.matched.extend(matched.iter().cloned());
                if rank.total_cmp(&evidence.lexical_rank).is_lt() {
                    evidence.lexical_rank = rank;
                }
                if let Some(ordinal) = ordinal
                    && name_terms
                        .split_whitespace()
                        .map(|word| key_for(word, true))
                        .any(|word| query_terms.iter().any(|term| term.as_str() == word))
                {
                    // Qualified/path words may support the file, but cannot
                    // recruit every unrelated symbol in that same namespace.
                    evidence.ordinals.insert(ordinal);
                }
            }
            // shortcut: lexical task matching needs two supported words for longer queries, add measured semantic selection in a later phase.
            if !(matched.len() == 1 && query_terms.len() == 1
                || matched.len() >= 2 && matched.len() * 2 >= query_terms.len())
                || automatic && (matched.len() < 2 || matched.len() * 3 < query_terms.len() * 2)
            {
                continue;
            }
            if !allowed(&path) {
                continue;
            }
            if let Some(mut row) = symbol(conn, scope, &path, ordinal)? {
                let named: BTreeSet<_> = name_terms.split_whitespace().map(code_key).collect();
                if automatic
                    && query_terms
                        .iter()
                        .filter(|term| named.contains(term.as_str()))
                        .count()
                        < 2
                {
                    row = file_row(&path);
                }
                row["reason"] = json!("task_terms");
                row["matched_terms"] = json!(matched);
                add(
                    &mut candidates,
                    row,
                    if automatic { 3 } else { 2 },
                    matched.len() * 1000 / query_terms.len(),
                    rank,
                    if matched.len() == query_terms.len() {
                        GraphSeed::from_ordinal(ordinal)
                    } else {
                        GraphSeed::Symbols(BTreeSet::new())
                    },
                );
            }
        }
    }
    let mut memory_files = 0;
    let eligible_memory = |memory: &Memory| -> Result<bool> {
        if memory.files.is_empty() {
            return Ok(false);
        }
        for file in &memory.files {
            let path = file.replace('\\', "/");
            let path = path.strip_prefix("./").unwrap_or(&path);
            if !allowed(path)
                || !conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM codebase_files WHERE project_id=? AND path=?)",
                    params![scope.id(), path],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let memories = if automatic {
        retrieval::code_memories_in_snapshot(conn, scope, query, &eligible_memory)?
    } else {
        retrieval::code_memories(conn, scope, query, &eligible_memory)?
    };
    for selected in memories {
        if automatic && (selected.matched_terms.len() < 2 || selected.score < 0.65) {
            continue;
        }
        let reference = json!({"id":selected.memory.id,"revision":selected.memory.revision,
            "kind":selected.memory.kind,"branch":selected.memory.branch,"matched_terms":selected.matched_terms});
        for file in &selected.memory.files {
            if memory_files == MAX_CANDIDATES {
                truncated = true;
                break;
            }
            memory_files += 1;
            let path = file.replace('\\', "/");
            let path = path.strip_prefix("./").unwrap_or(&path);
            if !allowed(path) {
                continue;
            }
            let linked = if automatic {
                Some(
                    candidates
                        .get(path)
                        .map_or_else(|| file_row(path), |candidate| candidate.row.clone()),
                )
            } else {
                symbol(conn, scope, path, None)?
            };
            if let Some(mut row) = linked {
                row["reason"] = json!("relevant_memory");
                row["matched_terms"] = json!([]);
                add(
                    &mut candidates,
                    row,
                    2,
                    (selected.score * 1000.0) as usize,
                    0.0,
                    GraphSeed::File,
                );
                if let Some(candidate) = candidates.get_mut(path) {
                    candidate
                        .memory_refs
                        .insert(selected.memory.id.clone(), reference.clone());
                }
            }
        }
    }
    if !automatic {
        let supplemental = !candidates.is_empty();
        let strongest = candidates
            .values()
            .map(|hit| hit.evidence)
            .max()
            .unwrap_or(0);
        let anchored = candidates
            .values()
            .any(|candidate| candidate.tier < 2 || !candidate.memory_refs.is_empty());
        // Prose can use words absent from the index. Count distinct concepts
        // in the bounded postings, never source text or another project.
        let observed = file_evidence
            .values()
            .flat_map(|hit| &hit.matched)
            .collect::<BTreeSet<_>>()
            .len();
        for (path, evidence) in &mut file_evidence {
            let matched = evidence.matched.len();
            let partial = matched * 2 < query_terms.len();
            if anchored {
                break;
            }
            if let Some(selected) = candidates.get_mut(path) {
                // One selected symbol may represent a file whose other
                // declarations supply the rest of the requested concepts.
                if matched == query_terms.len() && selected.evidence < 1000 {
                    selected.graph_seed =
                        GraphSeed::Symbols(std::mem::take(&mut evidence.ordinals));
                }
                continue;
            }
            let score = matched * 1000 / query_terms.len();
            if score <= strongest
                || matched < 2
                || partial && (matched < 3 || matched * 2 < observed || evidence.ordinals.len() < 2)
                || !allowed(path)
            {
                continue;
            }
            let mut row = file_row(path);
            row["reason"] = json!("file_task_match");
            row["matched_terms"] = json!(evidence.matched);
            add(
                &mut candidates,
                row,
                if supplemental { 4 } else { 2 },
                score,
                evidence.lexical_rank,
                GraphSeed::Symbols(if supplemental || partial {
                    // A weaker match cannot justify expanding to other files.
                    BTreeSet::new()
                } else {
                    std::mem::take(&mut evidence.ordinals)
                }),
            );
        }
        // Compare symbols and collective matches separately. Weak symbol
        // matches should not dilute a better-supported declaration.
        if !anchored && let Some(best) = candidates.values().map(|hit| hit.evidence).max() {
            candidates.retain(|path, hit| {
                if hit.row["reason"] == "task_terms" {
                    return hit.evidence == strongest;
                }
                hit.evidence == best
                    || std::path::Path::new(path)
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .is_some_and(|stem| {
                            file_evidence[path].matched.contains(key_for(stem, true))
                        })
            });
        }
    }
    let mut ranked: Vec<_> = candidates.values().collect();
    ranked.sort_by(|a, b| order(a, b));
    let seeds: Vec<_> = ranked
        .iter()
        .take(15)
        .map(|c| {
            (
                c.row["path"].as_str().unwrap().to_owned(),
                c.graph_seed.clone(),
            )
        })
        .collect();
    let graph_truncated: Option<bool> = if exists(conn, "codebase_graph_state")?
        && exists(conn, "codebase_edges")?
    {
        conn.query_row(
            "SELECT truncated FROM codebase_graph_state WHERE project_id=? AND version=? AND generation=?",
            params![scope.id(), codebase_graph::GRAPH_VERSION, generation],
            |row| row.get::<_, bool>(0),
        ).optional()?
    } else {
        None
    };
    let graph_ready = graph_truncated.is_some();
    truncated |= graph_truncated.unwrap_or(false);
    let mut examined_edges = 0;
    if graph_ready && !automatic {
        if !codebase_graph::query_indexes_ready(conn)? {
            return Ok(missing());
        }
        for (seed, graph_seed) in seeds {
            let Some(sql) = graph_seed.edges_sql() else {
                continue;
            };
            let needs_support = candidates[&seed].row["reason"] == "file_task_match"
                && candidates[&seed].evidence < 1000;
            let remaining = MAX_EDGES - examined_edges;
            if remaining == 0 {
                truncated = true;
                break;
            }
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(
                params_from_iter(graph_seed.edge_parameters(scope, &seed, remaining + 1)),
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )?;
            for (count, row) in rows.enumerate() {
                if count == remaining {
                    truncated = true;
                    break;
                }
                examined_edges += 1;
                let (source, source_ordinal, target, target_ordinal, kind, line) = row?;
                let (path, ordinal) = if source == seed {
                    (target, target_ordinal)
                } else {
                    (source, source_ordinal)
                };
                if needs_support
                    && !file_evidence.get(&path).is_some_and(|hit| {
                        hit.matched
                            .iter()
                            .any(|term| !file_evidence[&seed].matched.contains(term))
                    })
                {
                    continue;
                }
                if !allowed(&path) || !allowed(&seed) || candidates.contains_key(&path) {
                    continue;
                }
                if let Some(mut row) = symbol(conn, scope, &path, ordinal)? {
                    row["reason"] = json!("direct_reference");
                    row["matched_terms"] = json!([]);
                    row["via"] = json!({"path":seed,"kind":kind,"line":line});
                    add(
                        &mut candidates,
                        row,
                        3,
                        0,
                        0.0,
                        GraphSeed::from_ordinal(ordinal),
                    );
                }
            }
        }
    } else if !graph_ready && !automatic && !candidates.is_empty() {
        truncated = true;
    }
    let mut ranked: Vec<_> = candidates.into_values().collect();
    ranked.sort_by(order);
    truncated |= ranked.len() > limit;
    let mut results: Vec<_> = ranked
        .into_iter()
        .take(limit)
        .map(|mut candidate| {
            candidate.row["memory_refs"] =
                json!(candidate.memory_refs.into_values().collect::<Vec<_>>());
            candidate.row
        })
        .collect();
    loop {
        let result = json!({"state":"ready","reason":if graph_ready {None::<&str>}else{Some("reference_index_missing")},
            "results":results,"truncated":truncated,"analyzed_files":0,
            "examined_candidates":examined,"examined_edges":examined_edges});
        if serde_json::to_vec(&result)
            .map_err(|_| MemoryError::Storage)?
            .len()
            <= MAX_BYTES
        {
            return Ok(result);
        }
        if results.pop().is_none() {
            return Err(MemoryError::Storage);
        }
        truncated = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryStore, SaveInput};

    fn fixture() -> (tempfile::TempDir, Scope, Connection) {
        let directory = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(directory.path()).unwrap();
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        store
            .save(
                &scope,
                &SaveInput {
                    title: "Fixture registration".into(),
                    text: "Unrelated fixture finding".into(),
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let conn = store.into_connection();
        conn.execute(
            "INSERT INTO codebase_state VALUES(?,1,NULL,0,NULL,'fixture',3,3,0)",
            [scope.id()],
        )
        .unwrap();
        for (path, name) in [
            ("src/queue.rs", "CamelCaseDispatch"),
            ("src/other.rs", "snake_case_dispatch"),
            ("src/entry.rs", "open_chat"),
        ] {
            conn.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        conn.execute_batch("CREATE TABLE codebase_graph_state(project_id TEXT,version INTEGER,generation INTEGER,truncated INTEGER);
            CREATE TABLE codebase_edges(project_id TEXT,id INTEGER,source_path TEXT,source_ordinal INTEGER,target_path TEXT,target_ordinal INTEGER,kind TEXT,resolution TEXT,source_line INTEGER,target_crate TEXT,lookup_name TEXT);
            CREATE INDEX codebase_edges_source ON codebase_edges(project_id,source_path);
            CREATE INDEX codebase_edges_incoming ON codebase_edges(project_id,target_path,target_ordinal,target_crate,resolution,kind);
            CREATE INDEX codebase_edges_uncertain ON codebase_edges(project_id,lookup_name,resolution);").unwrap();
        conn.execute(
            "INSERT INTO codebase_graph_state VALUES(?,?,1,0)",
            params![scope.id(), codebase_graph::GRAPH_VERSION],
        )
        .unwrap();
        conn.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
            VALUES(?,1,'src/entry.rs',0,'src/queue.rs',0,'call','resolved',7)", [scope.id()]).unwrap();
        publish(&conn, &scope, 1).unwrap();
        (directory, scope, conn)
    }

    #[test]
    fn weak_lexical_candidates_do_not_trigger_filesystem_validation() {
        let (_directory, scope, conn) = fixture();
        let validated = std::cell::Cell::new(0);
        let allowed = |path: &str| {
            if path.starts_with("src/") {
                validated.set(validated.get() + 1);
            }
            true
        };
        let result = context(
            &conn,
            &scope,
            "dispatch galaxy zebra telescope",
            10,
            &allowed,
        )
        .unwrap();
        assert!(result["results"].as_array().unwrap().is_empty());
        assert_eq!(validated.get(), 0);
        let denied = context(&conn, &scope, "case dispatch", 10, &|_| false).unwrap();
        assert!(denied["results"].as_array().unwrap().is_empty());
    }

    fn add_file_symbols(conn: &Connection, scope: &Scope, path: &str, names: &[&str]) {
        conn.execute(
            "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
            params![scope.id(), path],
        )
        .unwrap();
        for (ordinal, &name) in names.iter().enumerate() {
            conn.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,?,?,?,'function','fn()',?,?)",
                params![
                    scope.id(),
                    path,
                    ordinal as i64,
                    name,
                    name,
                    (ordinal * 3 + 1) as i64,
                    (ordinal * 3 + 3) as i64
                ],
            )
            .unwrap();
        }
    }

    #[test]
    fn manual_programming_vocabulary_is_bounded_and_keeps_automatic_normalization() {
        let mut seen = BTreeSet::new();
        for &family in MANUAL_CONCEPTS {
            assert!(!family.is_empty() && family.len() <= MAX_CODE_VARIANTS);
            for &variant in family {
                assert!(seen.insert(variant), "duplicate manual variant: {variant}");
                assert_eq!(key_for(variant, true), family[0]);
                assert_eq!(key_for(variant, false), code_key(variant));
                let legacy = code_variants(variant);
                if !legacy.is_empty() {
                    assert_eq!(legacy[0], family[0]);
                    assert!(legacy.iter().all(|word| family.contains(word)));
                }
            }
        }
        for (english, spanish) in [
            ("restore archived branch", "restaurar rama archivada"),
            ("purge pending job", "purgar trabajo pendiente"),
            ("restart idle worker", "reiniciar auxiliar inactivo"),
            ("capture atomic event", "captura atómica evento"),
            ("filter secret transcript", "filtrar secretos transcript"),
            ("branch memory visible", "rama recuerdos visibles"),
            ("reopen caller transaction", "reabrir llamador transacción"),
            ("authenticate private pipe", "autenticar privado tubería"),
            ("store source credential", "guardar fuente credencial"),
            (
                "ack context flush response",
                "acuse contexto vaciar respuesta",
            ),
        ] {
            assert_eq!(
                task_terms_for(english, true),
                task_terms_for(spanish, true),
                "{english} / {spanish}"
            );
        }
        assert_eq!(key_for("solicitude", true), "request");
        assert_eq!(key_for("visibl", true), "visibility");
        assert_ne!(key_for("pipe", true), key_for("channel", true));
        assert_ne!(key_for("ack", true), key_for("confirm", true));

        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(
            &tx,
            &scope,
            "src/selected.rs",
            &["restart_idle_worker_0042"],
        );
        add_file_symbols(&tx, &scope, "src/sibling.rs", &["restart_idle_worker_0043"]);
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let changes = conn.total_changes();
        for query in [
            "restart idle helper 0042",
            "reiniciar auxiliar inactivo 0042",
        ] {
            let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
            let rows = result["results"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{query}: {result}");
            assert_eq!(rows[0]["path"], "src/selected.rs");
        }
        assert!(
            automatic_hints(&conn, &scope, "reiniciar auxiliar inactivo 0042", 3)
                .unwrap()
                .is_empty()
        );
        assert!(
            context(
                &conn,
                &scope,
                "reiniciar auxiliar inactivo 0049",
                10,
                &|_| true
            )
            .unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            context(&conn, &scope, "worker astronomy", 10, &|_| true).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(conn.total_changes(), changes);
    }

    #[test]
    fn manual_file_supplement_requires_stronger_coverage_without_new_graph_seeds() {
        let (_directory, scope, conn) = fixture();
        let query = "read settings validate headers commit changes";
        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(&tx, &scope, "src/weak.rs", &["read_settings_validate"]);
        add_file_symbols(
            &tx,
            &scope,
            "src/operations.rs",
            &["read_settings", "validate_headers", "commit_changes"],
        );
        add_file_symbols(&tx, &scope, "src/neighbor.rs", &["opaque_helper"]);
        tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
            VALUES(?,100,'src/operations.rs',0,'src/neighbor.rs',0,'call','resolved',7)",[scope.id()]).unwrap();
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let changes = conn.total_changes();
        let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{result}");
        assert_eq!(rows[0]["path"], "src/weak.rs");
        assert_eq!(rows[0]["reason"], "task_terms");
        assert_eq!(rows[1]["path"], "src/operations.rs");
        assert_eq!(rows[1]["reason"], "file_task_match");
        assert_eq!(rows[1]["matched_terms"].as_array().unwrap().len(), 6);
        assert_eq!(result["examined_edges"], 0);
        assert!(automatic_hints(&conn, &scope, query, 3).unwrap().is_empty());
        let denied = context(&conn, &scope, query, 10, &|path| {
            path != "src/operations.rs"
        })
        .unwrap();
        assert_eq!(denied["results"].as_array().unwrap().len(), 1);
        assert_eq!(denied["results"][0]["path"], "src/weak.rs");
        let bounded = context(&conn, &scope, query, 1, &|_| true).unwrap();
        assert_eq!(bounded["results"].as_array().unwrap().len(), 1);
        assert_eq!(bounded["results"][0]["path"], "src/weak.rs");
        assert_eq!(conn.total_changes(), changes);

        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(
            &tx,
            &scope,
            "src/full.rs",
            &["read_settings_validate_headers_commit_changes"],
        );
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let strong = context(&conn, &scope, query, 10, &|_| true).unwrap();
        assert!(
            strong["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["path"] != "src/operations.rs")
        );
    }

    #[test]
    fn manual_file_evidence_combines_symbols_but_not_files_or_automatic_hints() {
        let (_directory, scope, conn) = fixture();
        let query = "read settings validate headers commit changes";
        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(
            &tx,
            &scope,
            "src/operations.rs",
            &[
                "read_settings",
                "validate_headers",
                "commit_changes",
                "noise_only",
            ],
        );
        for path in [
            "src/alpha.rs",
            "src/beta.rs",
            "src/gamma.rs",
            "src/unrelated.rs",
        ] {
            add_file_symbols(&tx, &scope, path, &["opaque_helper"]);
        }
        for (id, ordinal, path) in [
            (100, 0, "src/alpha.rs"),
            (101, 1, "src/beta.rs"),
            (102, 2, "src/gamma.rs"),
            (103, 3, "src/unrelated.rs"),
        ] {
            tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
                VALUES(?,?,'src/operations.rs',?,?,0,'call','resolved',7)",params![scope.id(),id,ordinal,path]).unwrap();
        }
        tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
            VALUES(?,104,'src/entry.rs',0,'src/operations.rs',0,'call','resolved',7)",[scope.id()]).unwrap();
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let changes = conn.total_changes();
        let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
        assert_eq!(result["results"][0]["reason"], "file_task_match");
        assert_eq!(result["results"][0]["kind"], "file");
        for field in [
            "name",
            "qualified_name",
            "signature",
            "start_line",
            "end_line",
        ] {
            assert!(result["results"][0][field].is_null(), "{field}");
        }
        assert_eq!(
            result["results"][0]["matched_terms"]
                .as_array()
                .unwrap()
                .len(),
            6
        );
        assert_eq!(result["examined_candidates"], 3);
        // Two incidental concepts do not establish a task when most of its
        // content has no support, even when separate declarations supply both.
        let incompatible = "settings headers unattended opaque pipelines gracefully";
        assert!(
            context(&conn, &scope, incompatible, 10, &|_| true).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            automatic_hints(&conn, &scope, incompatible, 3)
                .unwrap()
                .is_empty()
        );
        let prose = "settings headers changes unattended opaque pipelines gracefully";
        let partial = context(&conn, &scope, prose, 10, &|_| true).unwrap();
        let rows = partial["results"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["path"], "src/operations.rs");
        assert_eq!(rows[0]["reason"], "file_task_match");
        assert_eq!(rows[0]["matched_terms"].as_array().unwrap().len(), 3);
        assert_eq!(partial["examined_edges"], 0);
        assert!(automatic_hints(&conn, &scope, prose, 3).unwrap().is_empty());
        assert!(
            context(&conn, &scope, prose, 10, &|_| false).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let two_supported = context(&conn, &scope, "read settings", 10, &|_| true).unwrap();
        assert_eq!(two_supported["results"][0]["name"], "read_settings");
        assert_eq!(two_supported["results"][0]["reason"], "task_terms");
        let two_collective = context(&conn, &scope, "settings headers", 10, &|_| true).unwrap();
        assert_eq!(two_collective["results"][0]["path"], "src/operations.rs");
        assert_eq!(two_collective["results"][0]["reason"], "file_task_match");
        let paths: BTreeSet<_> = result["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            BTreeSet::from([
                "src/operations.rs",
                "src/alpha.rs",
                "src/beta.rs",
                "src/gamma.rs",
                "src/entry.rs"
            ])
        );
        assert!(automatic_hints(&conn, &scope, query, 3).unwrap().is_empty());
        let exact = context(&conn, &scope, "read_settings", 10, &|_| true).unwrap();
        assert_eq!(exact["results"][0]["reason"], "exact_match");
        assert_eq!(exact["results"][0]["name"], "read_settings");
        assert!(
            exact["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| !matches!(
                    row["path"].as_str(),
                    Some("src/beta.rs" | "src/gamma.rs" | "src/unrelated.rs")
                ))
        );
        let whole = context(&conn, &scope, "src/operations.rs", 10, &|_| true).unwrap();
        assert!(
            whole["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["path"] == "src/unrelated.rs")
        );
        assert!(
            context(&conn, &scope, query, 10, &|path| path
                != "src/operations.rs")
            .unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        for negative in [
            "read settings astronomy galaxy volcano saffron",
            "memory astronomy",
        ] {
            assert!(
                context(&conn, &scope, negative, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(conn.total_changes(), changes);

        let (_split_directory, split_scope, split) = fixture();
        let tx = split.unchecked_transaction().unwrap();
        for (path, name) in [
            ("src/a.rs", "read_settings"),
            ("src/b.rs", "validate_headers"),
            ("src/c.rs", "commit_changes"),
        ] {
            add_file_symbols(&tx, &split_scope, path, &[name]);
        }
        publish(&tx, &split_scope, 1).unwrap();
        tx.commit().unwrap();
        assert!(
            context(&split, &split_scope, query, 10, &|_| true).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            automatic_hints(&split, &split_scope, query, 3)
                .unwrap()
                .is_empty()
        );
        assert!(
            context(&split, &split_scope, prose, 10, &|_| true).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            automatic_hints(&split, &split_scope, prose, 3)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn numeric_path_and_multiple_symbols_can_cover_the_whole_query() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        let path = "src/flow_0042_0007.rs";
        add_file_symbols(
            &tx,
            &scope,
            path,
            &[
                "read_settings",
                "validate_headers",
                "commit_changes",
                "unrelated",
            ],
        );
        for ordinal in 0..4 {
            let target = format!("src/helper_{ordinal}.rs");
            add_file_symbols(&tx, &scope, &target, &["opaque_helper"]);
            tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
                VALUES(?,?,?,?,?,0,'call','resolved',7)", params![scope.id(), 110+ordinal, path, ordinal, target]).unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let query = "read settings validate headers commit changes 0042 0007";
        let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows[0]["path"], path);
        assert_eq!(rows.len(), 4);
        assert_eq!(result["examined_edges"], 3);
        assert!(rows.iter().all(|row| row["path"] != "src/helper_3.rs"));
    }

    #[test]
    fn partial_symbols_keep_the_strongest_eligible_declarations() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(&tx, &scope, "src/a.rs", &["render_pixel_column_width"]);
        add_file_symbols(&tx, &scope, "src/b.rs", &["render_pixel_column"]);
        add_file_symbols(&tx, &scope, "src/c.rs", &["pixel_render_width_column"]);
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let query = "render pixel column width viewport";
        let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row["path"] != "src/b.rs"));
        let filtered = context(&conn, &scope, query, 10, &|path| path == "src/b.rs").unwrap();
        assert_eq!(filtered["results"][0]["path"], "src/b.rs");
    }

    #[test]
    fn partial_collective_match_only_follows_complementary_references() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(&tx, &scope, "src/grid.rs", &["column", "pixel", "width"]);
        add_file_symbols(&tx, &scope, "src/device.rs", &["viewport"]);
        add_file_symbols(&tx, &scope, "src/unrelated.rs", &["column"]);
        for (id, path) in [(101, "src/device.rs"), (102, "src/unrelated.rs")] {
            tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
                VALUES(?,?,'src/grid.rs',0,?,0,'call','resolved',7)", params![scope.id(), id, path]).unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let result = context(
            &conn,
            &scope,
            "column pixel width viewport margin",
            10,
            &|_| true,
        )
        .unwrap();
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["path"], "src/grid.rs");
        assert_eq!(rows[1]["path"], "src/device.rs");
        assert_eq!(rows[1]["reason"], "direct_reference");
    }

    #[test]
    fn partial_file_matches_keep_best_eligible_coverage_and_ties() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        for path in ["src/first.rs", "src/second.rs"] {
            add_file_symbols(&tx, &scope, path, &["column", "width", "pixel", "viewport"]);
        }
        add_file_symbols(&tx, &scope, "src/weak.rs", &["width", "pixel", "rendering"]);
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let query = "column width pixel viewport rendering irregular output foreground boundaries";
        let all = context(&conn, &scope, query, 10, &|_| true).unwrap();
        assert_eq!(all["results"].as_array().unwrap().len(), 2);
        assert!(
            all["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["path"] != "src/weak.rs")
        );
        let filtered = context(&conn, &scope, query, 10, &|path| path == "src/weak.rs").unwrap();
        assert_eq!(filtered["results"][0]["path"], "src/weak.rs");
        let tx = conn.unchecked_transaction().unwrap();
        add_file_symbols(
            &tx,
            &scope,
            "src/pixel.rs",
            &["pixel", "width", "rendering"],
        );
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let named = context(&conn, &scope, query, 10, &|_| true).unwrap();
        assert!(
            named["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["path"] == "src/pixel.rs")
        );
    }

    #[test]
    fn manual_file_evidence_uses_name_seeds_and_keeps_numeric_qualifiers() {
        let (_directory, scope, conn) = fixture();
        let query = "read settings validate headers commit changes";
        let tx = conn.unchecked_transaction().unwrap();
        let names = [
            "settings",
            "validate",
            "headers",
            "commit",
            "changes",
            "noise_only",
        ];
        add_file_symbols(&tx, &scope, "src/read/workflow.rs", &names);
        for (ordinal, name) in names.iter().enumerate() {
            tx.execute("UPDATE codebase_symbols SET qualified_name=? WHERE project_id=? AND path='src/read/workflow.rs' AND ordinal=?",
                params![format!("read::workflow::{name}"),scope.id(),ordinal as i64]).unwrap();
            let path = format!("src/helper_{}.rs", ordinal);
            add_file_symbols(&tx, &scope, &path, &["opaque_helper"]);
            tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
                VALUES(?,?,'src/read/workflow.rs',?,?,0,'call','resolved',7)",params![scope.id(),200+ordinal as i64,ordinal as i64,path]).unwrap();
        }
        for number in ["0042", "0043"] {
            add_file_symbols(
                &tx,
                &scope,
                &format!("src/flow_{number}.rs"),
                &["read_settings", "validate_headers", "commit_changes"],
            );
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let result = context(&conn, &scope, query, 10, &|path| {
            !path.starts_with("src/flow_")
        })
        .unwrap();
        assert_eq!(result["results"][0]["path"], "src/read/workflow.rs");
        assert_eq!(result["results"][0]["reason"], "file_task_match");
        assert_eq!(result["results"].as_array().unwrap().len(), 6);
        assert!(
            result["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["path"] != "src/helper_5.rs")
        );
        assert!(GraphSeed::Symbols(BTreeSet::new()).edges_sql().is_none());
        let number = context(&conn, &scope, &format!("{query} 0042"), 10, &|_| true).unwrap();
        assert_eq!(number["results"][0]["path"], "src/flow_0042.rs");
        assert_eq!(number["results"][0]["reason"], "file_task_match");
        assert!(
            number["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["path"] != "src/flow_0043.rs")
        );
        for suffix in ["42", "0044", "0042 0007"] {
            assert!(context(&conn,&scope,&format!("{query} {suffix}"),10,&|_|true).unwrap()["results"].as_array().unwrap().is_empty(),"{suffix}");
        }
        assert!(
            automatic_hints(&conn, &scope, &format!("{query} 0042"), 3)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn manual_file_evidence_keeps_existing_candidate_and_byte_budgets() {
        let (_directory, scope, conn) = fixture();
        let concepts: Vec<_> = (0..32)
            .map(|index| {
                format!(
                    "concept{}{}",
                    char::from(b'a' + (index / 16) as u8),
                    char::from(b'a' + (index % 16) as u8)
                )
            })
            .collect();
        let query = concepts.join(" ");
        let names: Vec<_> = concepts.chunks(11).map(|words| words.join("_")).collect();
        let name_refs: Vec<_> = names.iter().map(String::as_str).collect();
        let prefix = format!("src/{}/", ("x".repeat(64) + "/").repeat(62));
        let tx = conn.unchecked_transaction().unwrap();
        for index in 0..50 {
            add_file_symbols(
                &tx,
                &scope,
                &format!("{prefix}file_{index:03}.rs"),
                &name_refs,
            );
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let result = context(&conn, &scope, &query, 15, &|_| true).unwrap();
        assert_eq!(result["examined_candidates"], MAX_CANDIDATES);
        assert_eq!(result["truncated"], true);
        assert!(!result["results"].as_array().unwrap().is_empty());
        assert!(result["results"].as_array().unwrap().len() < 15);
        assert!(serde_json::to_vec(&result).unwrap().len() <= MAX_BYTES);
        assert!(
            result["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["kind"] == "file" && row["reason"] == "file_task_match")
        );
    }

    #[test]
    fn fts_exact_routes_reference_expansion_and_abstention_are_bounded() {
        let (_directory, scope, conn) = fixture();
        let selected = context(&conn, &scope, "camel case", 10, &|_| true).unwrap();
        assert_eq!(selected["results"][0]["path"], "src/queue.rs");
        assert_eq!(selected["results"][0]["reason"], "task_terms");
        assert_eq!(selected["results"][1]["path"], "src/entry.rs");
        assert_eq!(selected["results"][1]["reason"], "direct_reference");
        assert_eq!(selected["results"][1]["via"]["line"], 7);
        let partial = context(&conn, &scope, "camel case message", 10, &|_| true).unwrap();
        assert_eq!(partial["results"][0]["path"], "src/queue.rs");
        assert_eq!(partial["results"].as_array().unwrap().len(), 1);
        assert_eq!(partial["examined_edges"], 0);
        let exact = context(&conn, &scope, "CamelCaseDispatch", 1, &|_| true).unwrap();
        assert_eq!(exact["results"][0]["reason"], "exact_match");
        assert_eq!(exact["results"].as_array().unwrap().len(), 1);
        assert_eq!(exact["truncated"], true);
        let routes = context(&conn, &scope, "case dispatch", 10, &|p| p != "src/entry.rs").unwrap();
        assert_eq!(routes["results"].as_array().unwrap().len(), 2);
        assert!(
            context(&conn, &scope, "galaxy zebra telescope", 10, &|_| true).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(selected["analyzed_files"], 0);
        conn.execute(
            "DELETE FROM codebase_state WHERE project_id=?",
            [scope.id()],
        )
        .unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM codebase_fts WHERE project_id=?",
                [scope.id()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            context(&conn, &scope, "camel case", 10, &|_| true).unwrap()["state"],
            "needs_reindex"
        );
    }

    #[test]
    fn symbol_seeds_keep_all_selected_ordinals_without_expanding_other_functions() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO codebase_symbols VALUES(?, 'src/queue.rs',1,'UnrelatedTask','UnrelatedTask','function','fn()',4,6)",
            [scope.id()],
        ).unwrap();
        for (path, name) in [
            ("src/primary.rs", "PrimaryHelper"),
            ("src/secondary.rs", "SecondaryHelper"),
            ("src/other_caller.rs", "OtherCaller"),
        ] {
            tx.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        // The unrelated edge sorts first. It must be filtered before LIMIT,
        // including when the selected symbol is the target of an incoming edge.
        for (id, source, source_ordinal, target, target_ordinal) in [
            (0, "src/queue.rs", 1, "src/secondary.rs", 0),
            (2, "src/other_caller.rs", 0, "src/queue.rs", 1),
            (3, "src/queue.rs", 0, "src/primary.rs", 0),
        ] {
            tx.execute("INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
                VALUES(?,?,?,?,?,?,'call','resolved',7)", params![scope.id(),id,source,source_ordinal,target,target_ordinal]).unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();

        let paths = |query: &str| {
            let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
            assert_eq!(result["analyzed_files"], 0);
            assert!(!result.to_string().contains("graph_seed"));
            result["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap().to_owned())
                .collect::<BTreeSet<_>>()
        };
        let focused: BTreeSet<String> = ["src/queue.rs", "src/entry.rs", "src/primary.rs"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(paths("CamelCaseDispatch"), focused);
        assert_eq!(paths("camel dispatch"), focused);
        let whole: BTreeSet<String> = [
            "src/queue.rs",
            "src/entry.rs",
            "src/primary.rs",
            "src/secondary.rs",
            "src/other_caller.rs",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(paths("src/queue.rs"), whole);
        assert_eq!(paths("CamelCaseDispatch UnrelatedTask"), whole);

        let seed = GraphSeed::from_ordinal(Some(0));
        let source: String = conn
            .prepare(&seed.edges_sql().unwrap())
            .unwrap()
            .query_row(
                params_from_iter(seed.edge_parameters(&scope, "src/queue.rs", 1)),
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(source, "src/entry.rs");
        let plans: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", seed.edges_sql().unwrap()))
            .unwrap()
            .query_map(
                params_from_iter(seed.edge_parameters(&scope, "src/queue.rs", 10)),
                |row| row.get(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for index in ["codebase_edges_source", "codebase_edges_incoming"] {
            assert!(plans.iter().any(|plan| plan.contains(index)), "{plans:?}");
        }
        let denied = context(&conn, &scope, "CamelCaseDispatch", 10, &|path| {
            path != "src/primary.rs"
        })
        .unwrap();
        assert!(
            denied["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["path"] != "src/primary.rs")
        );
    }

    #[test]
    fn reference_union_preserves_edge_identity_order_and_limit_with_path_indexes() {
        let (_directory, scope, conn) = fixture();
        for (id, source, target, kind, resolution) in [
            (2, "src/queue.rs", Some("src/queue.rs"), "call", "resolved"),
            (
                3,
                "src/queue.rs",
                Some("src/other.rs"),
                "import",
                "resolved",
            ),
            (4, "src/other.rs", Some("src/queue.rs"), "path", "resolved"),
            (5, "src/queue.rs", None, "call", "resolved"),
            (
                6,
                "src/queue.rs",
                Some("src/other.rs"),
                "call",
                "unresolved",
            ),
            (
                7,
                "src/queue.rs",
                Some("src/other.rs"),
                "reference",
                "resolved",
            ),
            (8, "src/queue.rs", Some("src/other.rs"), "call", "resolved"),
            (9, "src/queue.rs", Some("src/other.rs"), "call", "resolved"),
        ] {
            conn.execute(
                "INSERT INTO codebase_edges(project_id,id,source_path,source_ordinal,target_path,target_ordinal,kind,resolution,source_line)
                 VALUES(?,?,?,0,?,0,?,?,7)",
                params![scope.id(), id, source, target, kind, resolution],
            ).unwrap();
        }
        let original = "SELECT source_path,source_ordinal,target_path,target_ordinal,kind,source_line
            FROM codebase_edges WHERE project_id=?1 AND (source_path=?2 OR target_path=?2)
            AND resolution='resolved' AND kind IN('call','method','import','path','model','xml_ref','css_class') AND target_path IS NOT NULL
            ORDER BY CASE WHEN kind='call' THEN 0 WHEN kind='path' THEN 1 ELSE 2 END,id LIMIT ?3";
        let rows = |sql: &str, limit: usize| {
            conn.prepare(sql)
                .unwrap()
                .query_map(params![scope.id(), "src/queue.rs", limit as i64], |row| {
                    (0..6)
                        .map(|column| row.get::<_, rusqlite::types::Value>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        for limit in [1, 3, MAX_EDGES + 1] {
            assert_eq!(rows(CONTEXT_EDGES_SQL, limit), rows(original, limit));
        }
        assert_eq!(rows(CONTEXT_EDGES_SQL, MAX_EDGES + 1).len(), 6);
        let plans: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {CONTEXT_EDGES_SQL}"))
            .unwrap()
            .query_map(
                params![scope.id(), "src/queue.rs", (MAX_EDGES + 1) as i64],
                |row| row.get(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for (index, predicate) in [
            ("codebase_edges_source", "project_id=? AND source_path=?"),
            ("codebase_edges_incoming", "project_id=? AND target_path=?"),
        ] {
            assert!(
                plans
                    .iter()
                    .any(|plan| plan.contains(index) && plan.contains(predicate)),
                "{plans:?}"
            );
        }
        conn.execute_batch("DROP INDEX codebase_edges_source")
            .unwrap();
        let changes = conn.total_changes();
        assert_eq!(
            context(&conn, &scope, "CamelCaseDispatch", 10, &|_| true).unwrap()["state"],
            "needs_reindex"
        );
        assert_eq!(conn.total_changes(), changes);
        assert!(!codebase_graph::query_indexes_ready(&conn).unwrap());
    }

    #[test]
    fn identifier_words_keep_the_folded_scanner_and_programming_domains() {
        assert_eq!(
            terms("src/APIClient/camelCase_dispatch.rs"),
            ["api", "camel", "case", "client", "dispatch", "src"]
        );
        assert_eq!(terms("résuméParser"), ["parser", "resume"]);
        assert_eq!(
            terms("DecodeV2Packet"),
            ["2", "decode", "decodev2packet", "packet"]
        );
        let domains = terms("¿Dónde está el archivo del proyecto?");
        assert!(domains.iter().any(|word| word == "archivo"));
        assert!(domains.iter().any(|word| word == "proyecto"));
    }

    #[test]
    fn request_subject_preserves_operations_identifiers_negation_and_scanner_bounds() {
        for query in [
            "parse code",
            "analizar código",
            "update session state",
            "delete files",
            "actualizar estado de sesión",
            "borrar archivos",
            "Where is the code index?",
            "Please update the code",
            "Please find the code index",
            "Please find code_index",
            "Please find the code that",
            "Please find the code that does not delete files",
            "Localiza la función que no borra archivos",
            "Please find the function that reads files without caching",
            "Please find the function that reads a file without changing file paths",
            "Quiero actualizar el código que borra archivos sin registrar eventos",
        ] {
            assert!(task_request_subject(query).is_none(), "{query}");
        }
        for (query, subject) in [
            (
                "Please find the code that updates files before writing data",
                "updates files before writing data",
            ),
            (
                "Quiero actualizar el código que actualiza archivos",
                "actualiza archivos",
            ),
            (
                "Please find the function that reads renderer shard 0042",
                "reads renderer shard 0042",
            ),
            (
                "Please find the function that compares composite_0042_0007",
                "compares composite_0042_0007",
            ),
            (
                "Please find the function that parses HTTP2 packets",
                "parses HTTP2 packets",
            ),
            ("Localiza la función que lee engine0042", "lee engine0042"),
            ("Please find the function that reads gpt4o", "reads gpt4o"),
        ] {
            assert_eq!(
                task_request_subject(query).as_deref(),
                Some(subject),
                "{query}"
            );
            assert_eq!(task_terms(query), task_terms(subject), "{query}");
        }
        assert!(
            task_terms("Please find the function that reads renderer shard 0042")
                .contains(&"0042".into())
        );
        assert!(
            !task_terms("Please find the function that reads renderer shard 0042")
                .contains(&"42".into())
        );
        let composite = task_terms("Please find the function that compares composite_0042_0007");
        assert!(composite.contains(&"0042".into()) && composite.contains(&"0007".into()));
        assert_eq!(task_terms("parse code"), vec!["code", "parse"]);
        assert!(task_terms("update session state").contains(&"update".into()));
        assert!(task_terms("delete files").contains(&"delete".into()));
        let concepts = (0..40)
            .map(|index| {
                format!(
                    "feature{}{}",
                    char::from(b'a' + (index / 16) as u8),
                    char::from(b'a' + (index % 16) as u8)
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let query = format!("Please find the function that {concepts}");
        assert!(task_request_subject(&query).is_some());
        assert_eq!(task_terms(&query).len(), MAX_TERMS);
        let oversized = format!(
            "Please find the function that {}",
            "word ".repeat(MAX_REQUEST_WORDS)
        );
        assert!(task_request_subject(&oversized).is_none());
        assert!(task_terms(&oversized).len() <= MAX_TERMS);
        assert!(
            task_request_subject(&format!(
                "Please find the function that {}",
                "á".repeat(4096)
            ))
            .is_none()
        );
        assert!(task_request_subject("Please find\nthe function that reads files").is_none());

        let (_directory, scope, conn) = fixture();
        let exact = context(&conn, &scope, "Please find the function that `CamelCaseDispatch` without changing the existing callers", 10, &|_| true).unwrap();
        assert_eq!(exact["results"][0]["name"], "CamelCaseDispatch");
        assert_eq!(exact["results"][0]["reason"], "exact_match");
    }

    #[test]
    fn explicit_request_subjects_select_the_eight_predeclared_public_long_queries() {
        let (_directory, scope, conn) = fixture();
        let examples = [
            (
                "src/runtime/memory.rs",
                "MemorySession",
                "I would like to update the code that handles a memory session without changing the existing callers.",
                "handles a memory session",
            ),
            (
                "src/runtime/memory.rs",
                "MemorySession",
                "Quiero actualizar el código que gestiona una sesión de memoria sin cambiar los llamadores existentes.",
                "gestiona una sesión de memoria",
            ),
            (
                "src/storage/reader.rs",
                "read_file",
                "Before making a change, please locate the function that reads a file so I can check its behavior.",
                "reads a file",
            ),
            (
                "src/storage/reader.rs",
                "read_file",
                "Antes de hacer un cambio, localiza la función que lee un archivo para poder revisar su comportamiento.",
                "lee un archivo",
            ),
            (
                "src/fixtures/records.rs",
                "test_data",
                "Please help me find the implementation responsible for test data while preserving the public behavior.",
                "test data",
            ),
            (
                "src/fixtures/records.rs",
                "test_data",
                "Ayúdame a encontrar la implementación responsable de los datos de prueba conservando el comportamiento público.",
                "los datos de prueba",
            ),
            (
                "src/network/listener.rs",
                "service_event",
                "I need to understand where a service event is handled before modifying that part of the application.",
                "a service event is handled",
            ),
            (
                "src/network/listener.rs",
                "service_event",
                "Necesito entender dónde se gestiona un evento del servicio antes de modificar esa parte de la aplicación.",
                "se gestiona un evento del servicio",
            ),
        ];
        let tx = conn.unchecked_transaction().unwrap();
        for (path, name, _, _) in examples {
            tx.execute(
                "INSERT OR IGNORE INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            tx.execute(
                "INSERT OR IGNORE INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let changes = conn.total_changes();
        for (path, _, query, subject) in examples {
            assert_eq!(
                task_request_subject(query).as_deref(),
                Some(subject),
                "{query}"
            );
            assert_eq!(task_terms(query), task_terms(subject), "{query}");
            let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
            assert_eq!(result["results"][0]["path"], path, "{query}: {result}");
            assert_eq!(result["results"][0]["reason"], "task_terms");
            assert_eq!(
                automatic_hints(&conn, &scope, query, 3).unwrap()[0]["path"],
                path,
                "{query}"
            );
        }
        // Unsupported concepts cannot borrow evidence from a framing phrase or
        // from a different function. Existing short queries retain their match.
        for query in [
            "Please find the function that reads astronomy",
            "Localiza la función que lee astronomía",
            "Please help me find the implementation responsible for memory volcano while preserving the public behavior",
            "Ayúdame a encontrar la implementación responsable de memoria volcán conservando el comportamiento público",
            "memory astronomy",
            "memoria astronomía",
            "test nebula",
            "prueba nebulosa",
        ] {
            assert!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
            assert!(
                automatic_hints(&conn, &scope, query, 3).unwrap().is_empty(),
                "{query}"
            );
        }
        for (query, path) in [
            ("memory session", "src/runtime/memory.rs"),
            ("sesión memoria", "src/runtime/memory.rs"),
            ("read file", "src/storage/reader.rs"),
            ("leer archivo", "src/storage/reader.rs"),
            ("test data", "src/fixtures/records.rs"),
            ("prueba datos", "src/fixtures/records.rs"),
            ("service event", "src/network/listener.rs"),
            ("servicio evento", "src/network/listener.rs"),
        ] {
            assert_eq!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"][0]["path"],
                path,
                "{query}"
            );
        }
        assert_eq!(conn.total_changes(), changes);
    }

    #[test]
    fn request_wording_keeps_code_content_and_existing_public_prose_evidence() {
        for (query, content) in [
            (
                "Which code validates the schema before use?",
                "validates the schema before use",
            ),
            (
                "What code allocates a buffer before access?",
                "allocates a buffer before access",
            ),
            ("Find the code that reads files", "that reads files"),
            (
                "¿Qué código valida el esquema antes de usarlo?",
                "valida el esquema antes de usarlo",
            ),
            ("¿Cuál código lee archivos?", "lee archivos"),
            ("Localiza el código que lee archivos", "que lee archivos"),
        ] {
            assert_eq!(task_terms(query), task_terms(content), "{query}");
        }
        assert_eq!(task_terms("parse code"), vec!["code", "parse"]);
        assert_eq!(task_terms("analizar código"), vec!["code", "parse"]);
        assert_eq!(
            task_terms("Where is the code index?"),
            vec!["code", "index"]
        );
        assert!(
            task_terms("parse code that validates schema")
                .iter()
                .any(|word| word == "code")
        );
        assert!(
            task_terms("what code_index")
                .iter()
                .any(|word| word == "code")
        );

        let (_directory, scope, conn) = fixture();
        conn.execute(
            "INSERT INTO codebase_files VALUES(?,'src/code_parser.rs','fixture',NULL)",
            [scope.id()],
        )
        .unwrap();
        conn.execute("INSERT INTO codebase_symbols VALUES(?,'src/code_parser.rs',0,'parse_code','parse_code','function','fn()',1,3)", [scope.id()]).unwrap();
        publish(&conn, &scope, 1).unwrap();
        for query in ["parse code", "analizar código"] {
            let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
            assert_eq!(
                result["results"][0]["path"], "src/code_parser.rs",
                "{query}: {result}"
            );
            assert_eq!(
                automatic_hints(&conn, &scope, query, 3).unwrap()[0]["path"],
                "src/code_parser.rs"
            );
        }
    }

    #[test]
    fn manual_tasks_use_embedded_exact_anchors_without_weakening_lexical_coverage() {
        let (_directory, scope, conn) = fixture();
        for (query, path, name, reason) in [
            (
                "Please repair `CamelCaseDispatch` without changing unrelated behavior.",
                "src/queue.rs",
                "CamelCaseDispatch",
                "exact_match",
            ),
            (
                "Revisa `snake_case_dispatch` conservando el comportamiento de los consumidores.",
                "src/other.rs",
                "snake_case_dispatch",
                "exact_match",
            ),
            (
                "Explain the implementation in .\\src\\queue.rs before proposing changes.",
                "src/queue.rs",
                "CamelCaseDispatch",
                "exact_path",
            ),
        ] {
            let selected = context(&conn, &scope, query, 10, &|_| true).unwrap();
            assert_eq!(selected["results"][0]["path"], path, "{query}");
            assert_eq!(selected["results"][0]["name"], name, "{query}");
            assert_eq!(selected["results"][0]["reason"], reason, "{query}");
            assert_eq!(selected["results"][0]["matched_terms"], json!([]));
            assert_eq!(selected["analyzed_files"], 0);
            assert!(
                context(&conn, &scope, query, 10, &|_| false).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        for query in [
            "dispatch galaxy zebra telescope",
            "¿Dónde se priorizan los pendientes al abrir un chat?",
            "Please inspect ../src/queue.rs",
            "Please inspect C:\\src\\queue.rs",
        ] {
            assert!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
        }
    }

    #[test]
    fn exact_anchors_do_not_add_a_thousand_lexical_siblings_and_keep_multiple_targets() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        for index in 0..1000 {
            let path = format!("src/siblings/target_{index:04}.rs");
            let name = format!("CamelCaseDispatch_variant_{index:04}");
            tx.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        for query in [
            "CamelCaseDispatch",
            "Explain `CamelCaseDispatch` before changing behavior",
        ] {
            let selected = context(&conn, &scope, query, 10, &|_| true).unwrap();
            let paths: Vec<_> = selected["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap())
                .collect();
            assert_eq!(paths, ["src/queue.rs", "src/entry.rs"]);
            assert_eq!(selected["examined_candidates"], 1);
            assert_eq!(selected["results"][1]["reason"], "direct_reference");
        }
        let selected = context(
            &conn,
            &scope,
            "Compare `CamelCaseDispatch` and `snake_case_dispatch`.",
            10,
            &|_| true,
        )
        .unwrap();
        let paths: BTreeSet<_> = selected["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            BTreeSet::from(["src/entry.rs", "src/other.rs", "src/queue.rs"])
        );
        let hints = automatic_hints(
            &conn,
            &scope,
            "Compare `CamelCaseDispatch` and `snake_case_dispatch`.",
            3,
        )
        .unwrap();
        assert_eq!(hints.len(), 2);
        assert!(hints.iter().all(|row| row["reason"] == "exact_match"));
    }

    #[test]
    fn public_bilingual_tasks_use_code_concepts_without_rewriting_the_cache() {
        let (_directory, scope, conn) = fixture();
        let cases = [
            (
                "src/settings/load_options.rs",
                "read_configuration",
                "Where is the configuration read from disk?",
                "¿Dónde se lee la configuración del disco?",
            ),
            (
                "src/cache/flush_value.rs",
                "write_cache",
                "How does the cache write work?",
                "¿Cómo funciona la escritura de caché?",
            ),
            (
                "src/work/batch.rs",
                "enqueue_batch",
                "Where are batches enqueued for processing?",
                "¿Dónde se encolan los lotes para procesarlos?",
            ),
            (
                "src/router/destination.rs",
                "resolve_route",
                "How are routes resolved for a destination?",
                "¿Cómo se resuelven las rutas de un destino?",
            ),
            (
                "src/network/headers.rs",
                "parse_header",
                "Which function parses incoming headers?",
                "¿Qué función analiza los encabezados entrantes?",
            ),
            (
                "src/network/retry.rs",
                "retry_delay",
                "When is the retry delay calculated?",
                "¿Cuándo se calcula la demora de reintento?",
            ),
            (
                "src/sync/guard.rs",
                "acquire_lock",
                "Where is the lock acquired before access?",
                "¿Dónde se adquiere el bloqueo antes del acceso?",
            ),
            (
                "src/network/request.rs",
                "cancel_request",
                "How can a pending request be cancelled?",
                "¿Cómo se cancela una solicitud pendiente?",
            ),
            (
                "src/wire/packet.rs",
                "encode_packet",
                "Which code encodes an outgoing packet?",
                "¿Qué código codifica un paquete saliente?",
            ),
            (
                "src/files/temporary.rs",
                "clean_temporary",
                "Where are temporary files cleaned?",
                "¿Dónde se limpian los archivos temporales?",
            ),
        ];
        for (path, name, _, _) in cases {
            conn.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        publish(&conn, &scope, 1).unwrap();
        let changes = conn.total_changes();
        for (path, _, english, spanish) in cases {
            for query in [english, spanish] {
                let selected = context(&conn, &scope, query, 10, &|_| true).unwrap();
                assert_eq!(selected["results"][0]["path"], path, "{query}: {selected}");
                assert_eq!(selected["results"][0]["reason"], "task_terms");
                assert!(
                    selected["results"][0]["matched_terms"]
                        .as_array()
                        .unwrap()
                        .len()
                        >= 2
                );
            }
        }
        for query in [
            "Show recipes with saffron and cardamom",
            "¿Dónde encuentro constelaciones y galaxias lejanas?",
            "retry galaxy zebra telescope",
            "bloqueo planetas arrecifes volcanes",
            "describe telescope packets and saffron",
            "header horoscope mountains",
            "config ocean glacier nebula",
            "queue custard cinnamon origami",
            "cache painting blue horses",
            "temporal galaxias volcán cocina",
        ] {
            assert!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
            assert!(
                automatic_hints(&conn, &scope, query, 3).unwrap().is_empty(),
                "{query}"
            );
        }
        assert_eq!(conn.total_changes(), changes);
        assert_eq!(terms("src/encabezado.rs"), ["encabezado", "src"]);
        assert_eq!(
            task_terms("parse analizar header cabecera"),
            ["header", "parse"]
        );
    }

    #[test]
    fn general_rust_domains_use_bilingual_terms_without_merging_ambiguous_families() {
        let (_directory, scope, conn) = fixture();
        let cases = [
            (
                "src/versioning/comparison.rs",
                "compare_branches",
                "How are two Git branches compared?",
                "¿Cómo se comparan dos ramas de Git?",
            ),
            (
                "src/storage/abort_unit.rs",
                "rollback_transaction",
                "Where is a transaction rollback performed?",
                "¿Dónde se revierte una transacción fallida?",
            ),
            (
                "src/format/contract.rs",
                "validate_schema",
                "Which code validates the schema before use?",
                "¿Qué código valida el esquema antes de usarlo?",
            ),
            (
                "src/format/codec.rs",
                "serialize_record",
                "Where is a record serialized for storage?",
                "¿Dónde se serializa un registro para almacenarlo?",
            ),
            (
                "src/heap/arena.rs",
                "allocate_buffer",
                "Which code allocates a buffer before access?",
                "¿Qué código reserva un búfer antes del acceso?",
            ),
            (
                "src/machine/phases.rs",
                "transition_state",
                "Where are state transitions calculated?",
                "¿Dónde se calculan las transiciones de estado?",
            ),
            (
                "src/components/domain.rs",
                "bind_scope",
                "How is a scope bound to a component?",
                "¿Cómo se vincula un ámbito con un componente?",
            ),
            (
                "src/messages/delivery.rs",
                "dispatch_event",
                "Where is an event dispatched to consumers?",
                "¿Dónde se despacha un evento hacia consumidores?",
            ),
            (
                "src/catalog/recovery.rs",
                "rebuild_index",
                "Which code rebuilds a damaged index?",
                "¿Qué código reconstruye un índice dañado?",
            ),
            (
                "src/diagnostics/faults.rs",
                "report_error",
                "Where is an error reported to operators?",
                "¿Dónde se informa un error a operadores?",
            ),
            (
                "src/access/authorization.rs",
                "check_permission",
                "Which code checks the permission before execution?",
                "¿Qué código comprueba el permiso antes de ejecutar?",
            ),
            (
                "src/model/links.rs",
                "resolve_reference",
                "Where are references resolved across components?",
                "¿Dónde se resuelven referencias entre componentes?",
            ),
        ];
        let tx = conn.unchecked_transaction().unwrap();
        for (path, name, _, _) in cases {
            tx.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        let changes = conn.total_changes();
        for (path, _, english, spanish) in cases {
            for query in [english, spanish] {
                let selected = context(&conn, &scope, query, 10, &|_| true).unwrap();
                assert_eq!(selected["results"][0]["path"], path, "{query}: {selected}");
                assert!(
                    selected["results"][0]["matched_terms"]
                        .as_array()
                        .unwrap()
                        .len()
                        >= 2
                );
            }
        }
        for query in [
            "transaction saffron constellation volcano",
            "estado recetas azafrán astronomía",
            "schema custard origami telescope",
            "permiso arrecife galaxia cocina",
            "buffer horoscope cinnamon planet",
            "evento tortitas montaña océano",
            "scope glacier reef telescope",
            "rama pintura volcanes astronomía",
            "record saffron pastry constellation",
            "índice poesía especias planetas",
            "reference custard galaxy volcano",
            "error galaxias azafrán origami",
        ] {
            assert!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
            assert!(
                automatic_hints(&conn, &scope, query, 3).unwrap().is_empty(),
                "{query}"
            );
        }
        assert_eq!(conn.total_changes(), changes);
        assert_ne!(code_key("route"), code_key("path"));
        assert_ne!(code_key("record"), code_key("registry"));
        assert_eq!(
            task_terms("memory session project file memoria sesion proyecto archivo"),
            vec!["file", "memory", "project", "session"]
        );
    }

    #[test]
    fn programming_domain_plurals_keep_bilingual_query_and_index_concepts() {
        for (singular, plural, translated_plural) in [
            ("memory session", "memories sessions", "memorias sesiones"),
            ("read file", "read files", "leer archivos"),
            ("test data", "tests data", "pruebas datos"),
            ("code index", "codes indexes", "códigos índices"),
            ("tool report", "tools reports", "herramientas informes"),
        ] {
            let expected = task_terms(singular);
            assert_eq!(task_terms(plural), expected, "{plural}");
            assert_eq!(
                task_terms(translated_plural),
                expected,
                "{translated_plural}"
            );
            let indexed: BTreeSet<_> = terms(&plural.replace(' ', "_"))
                .iter()
                .map(|word| code_key(word).to_owned())
                .collect();
            assert!(
                expected.iter().all(|word| indexed.contains(word)),
                "{plural}: {indexed:?}"
            );
        }
    }

    #[test]
    fn programming_domain_terms_support_bilingual_code_queries_after_v2_rebuild() {
        let (_directory, scope, conn) = fixture();
        let examples = [
            (
                "src/domain_memory.rs",
                "MemorySession",
                "memory session",
                "sesión memoria",
            ),
            (
                "src/domain_file.rs",
                "read_file",
                "read file",
                "leer archivo",
            ),
            (
                "src/domain_data.rs",
                "test_data",
                "test data",
                "prueba datos",
            ),
            (
                "src/domain_project.rs",
                "project_scope",
                "project scope",
                "proyecto ámbito",
            ),
            (
                "src/domain_service.rs",
                "service_event",
                "service event",
                "servicio evento",
            ),
            (
                "src/domain_code.rs",
                "code_index",
                "code index",
                "código índice",
            ),
            (
                "src/domain_application.rs",
                "application_state",
                "application state",
                "aplicación estado",
            ),
            (
                "src/domain_system.rs",
                "system_event",
                "system event",
                "sistema evento",
            ),
            (
                "src/domain_local.rs",
                "local_file",
                "local file",
                "local archivo",
            ),
            (
                "src/domain_tool.rs",
                "tool_report",
                "tool report",
                "herramienta informe",
            ),
        ];
        let tx = conn.unchecked_transaction().unwrap();
        for (path, name, _, _) in examples {
            tx.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        // Version 2 persisted the memory-specific filtering. Queries may not
        // silently accept it even though its generation and counts are current.
        tx.execute(
            "UPDATE codebase_context_state SET version=2 WHERE project_id=?",
            [scope.id()],
        )
        .unwrap();
        tx.commit().unwrap();
        let changes = conn.total_changes();
        assert_eq!(
            context(&conn, &scope, "memory session", 10, &|_| true).unwrap()["state"],
            "needs_reindex"
        );
        assert_eq!(conn.total_changes(), changes);
        assert!(needs_rebuild(&conn, &scope).unwrap());
        let tx = conn.unchecked_transaction().unwrap();
        begin_rebuild(&tx, &scope, "public-domain-v3", 1).unwrap();
        tx.commit().unwrap();
        loop {
            let tx = conn.unchecked_transaction().unwrap();
            let progress =
                rebuild_batch(&tx, &scope, "public-domain-v3", 1, 256, &|| false).unwrap();
            tx.commit().unwrap();
            if progress.complete {
                break;
            }
        }
        let tx = conn.unchecked_transaction().unwrap();
        finish_rebuild(&tx, &scope, "public-domain-v3", 1).unwrap();
        tx.commit().unwrap();
        assert!(compatible(&conn, &scope, 1).unwrap());
        assert!(!needs_rebuild(&conn, &scope).unwrap());
        assert_eq!(
            conn.query_row(
                "SELECT version FROM codebase_context_state WHERE project_id=?",
                [scope.id()],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            3
        );
        let changes = conn.total_changes();
        for (path, _, en, es) in examples {
            for query in [en, es] {
                let result = context(&conn, &scope, query, 10, &|_| true).unwrap();
                assert!(
                    result["results"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|row| row["path"] == path),
                    "{query}: {result}"
                );
                assert!(
                    automatic_hints(&conn, &scope, query, 3)
                        .unwrap()
                        .iter()
                        .any(|row| row["path"] == path),
                    "{query}"
                );
            }
        }
        // A programming word alone in a two-concept query is insufficient:
        // neither unrelated lexical postings nor homonyms supply the other half.
        for query in [
            "memory astronomy",
            "memoria astronomía",
            "session galaxy",
            "sesión galaxia",
            "file astrology",
            "archivo astrología",
            "test nebula",
            "prueba nebulosa",
            "service violin",
            "servicio violín",
            "data volcano",
            "datos volcán",
        ] {
            assert!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
            assert!(
                automatic_hints(&conn, &scope, query, 3).unwrap().is_empty(),
                "{query}"
            );
        }
        assert_eq!(conn.total_changes(), changes);
    }

    #[test]
    fn automatic_hints_use_embedded_exact_names_and_abstain_from_weak_terms() {
        let (_directory, scope, conn) = fixture();
        let exact = automatic_hints(
            &conn,
            &scope,
            "Please update `CamelCaseDispatch`\nwithout changing callers",
            3,
        )
        .unwrap();
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0]["path"], "src/queue.rs");
        assert_eq!(exact[0]["symbol"], "CamelCaseDispatch");
        assert_eq!(exact[0]["reason"], "exact_match");
        assert_eq!(exact[0]["confidence"], "high");
        let path = automatic_hints(&conn, &scope, "Edit .\\src\\queue.rs", 3).unwrap();
        assert_eq!(path[0]["path"], "src/queue.rs");
        assert_eq!(path[0]["reason"], "exact_path");
        assert!(path[0]["symbol"].is_null());
        for query in [
            "../src/queue.rs",
            "/src/queue.rs",
            "..\\src\\queue.rs",
            "C:\\src\\queue.rs",
            "C:src/queue.rs",
            "\\\\server\\src\\queue.rs",
            "Please edit ../src/queue.rs",
            "src/../src/queue.rs",
        ] {
            assert!(
                automatic_hints(&conn, &scope, query, 3).unwrap().is_empty(),
                "{query}"
            );
        }
        let lexical = automatic_hints(&conn, &scope, "camel case", 3).unwrap();
        assert_eq!(lexical.len(), 1);
        assert_eq!(lexical[0]["path"], "src/queue.rs");
        for query in [
            "dispatch",
            "camel case galaxy zebra telescope",
            "galaxy zebra telescope",
            "",
        ] {
            assert!(automatic_hints(&conn, &scope, query, 3).unwrap().is_empty());
        }
        assert!(
            automatic_hints(&conn, &scope, "camel case", 4)
                .unwrap()
                .is_empty()
        );
        conn.execute(
            "UPDATE codebase_context_state SET truncated=1 WHERE project_id=?",
            [scope.id()],
        )
        .unwrap();
        assert!(
            automatic_hints(&conn, &scope, "CamelCaseDispatch", 3)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn automatic_hints_prioritize_live_memory_links_and_keep_the_limit() {
        let (directory, scope, conn) = fixture();
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        let memory = store
            .save(
                &scope,
                &SaveInput {
                    kind: super::super::model::MemoryKind::Decision,
                    title: "Camel case dispatch behavior".into(),
                    text: "Camel case dispatch is coordinated with the entry point.".into(),
                    files: vec!["src/other.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let hints = automatic_hints(&conn, &scope, "camel case", 1).unwrap();
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0]["path"], "src/other.rs");
        assert_eq!(hints[0]["reason"], "relevant_memory");
        assert!(hints[0]["symbol"].is_null());
        let exact = automatic_hints(&conn, &scope, "CamelCaseDispatch", 1).unwrap();
        assert_eq!(exact[0]["path"], "src/queue.rs");
        assert_eq!(exact[0]["reason"], "exact_match");
        assert!(
            automatic_hints(&conn, &scope, "dispatch", 3)
                .unwrap()
                .is_empty()
        );
        store.forget(&scope, &memory.id).unwrap();
        let hints = automatic_hints(&conn, &scope, "camel case", 1).unwrap();
        assert_eq!(hints[0]["path"], "src/queue.rs");
        assert_eq!(hints[0]["reason"], "task_terms");
    }

    #[test]
    fn automatic_file_memory_links_do_not_claim_unrelated_symbols() {
        let (directory, scope, conn) = fixture();
        conn.execute(
            "INSERT INTO codebase_files VALUES(?,'src/retry.rs','fixture',NULL)",
            [scope.id()],
        )
        .unwrap();
        for (ordinal, name) in [(0, "unrelated_bootstrap"), (1, "retry_backoff")] {
            conn.execute(
                "INSERT INTO codebase_symbols VALUES(?,'src/retry.rs',?, ?,?,'function','fn()',?,?)",
                params![scope.id(), ordinal, name, name, ordinal + 1, ordinal + 1],
            )
            .unwrap();
        }
        publish(&conn, &scope, 1).unwrap();
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        store
            .save(
                &scope,
                &SaveInput {
                    kind: super::super::model::MemoryKind::Decision,
                    title: "Retry backoff resilience policy".into(),
                    text: "Retry backoff resilience policy".into(),
                    files: vec!["src/retry.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let lexical = automatic_hints(&conn, &scope, "retry backoff", 1).unwrap();
        assert_eq!(lexical[0]["reason"], "relevant_memory");
        assert_eq!(lexical[0]["symbol"], "retry_backoff");
        let file = automatic_hints(&conn, &scope, "resilience policy", 1).unwrap();
        assert_eq!(file[0]["path"], "src/retry.rs");
        assert!(file[0]["symbol"].is_null());
        let path = automatic_hints(&conn, &scope, "src/retry.rs", 1).unwrap();
        assert_eq!(path[0]["reason"], "exact_path");
        assert!(path[0]["symbol"].is_null());
    }

    #[test]
    fn automatic_exact_qualified_names_allow_a_one_letter_crate() {
        let (_directory, scope, conn) = fixture();
        conn.execute(
            "UPDATE codebase_symbols SET name='retry_backoff',qualified_name='a::retry_backoff' WHERE project_id=? AND path='src/queue.rs'",
            [scope.id()],
        )
        .unwrap();
        publish(&conn, &scope, 1).unwrap();
        for query in ["a::retry_backoff", "Please update a::retry_backoff"] {
            let hints = automatic_hints(&conn, &scope, query, 1).unwrap();
            assert_eq!(hints[0]["reason"], "exact_match");
            assert_eq!(hints[0]["symbol"], "a::retry_backoff");
        }
    }

    #[test]
    fn automatic_path_and_module_terms_do_not_identify_a_symbol() {
        let (directory, scope, conn) = fixture();
        conn.execute(
            "INSERT INTO codebase_files VALUES(?,'src/retry_backoff.rs','fixture',NULL)",
            [scope.id()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codebase_symbols VALUES(?,'src/retry_backoff.rs',0,'unrelated_bootstrap','crate::retry_backoff::unrelated_bootstrap','function','fn()',1,3)",
            [scope.id()],
        )
        .unwrap();
        publish(&conn, &scope, 1).unwrap();
        let hints = automatic_hints(&conn, &scope, "retry backoff", 1).unwrap();
        assert_eq!(hints[0]["path"], "src/retry_backoff.rs");
        assert_eq!(hints[0]["reason"], "task_terms");
        assert!(hints[0]["symbol"].is_null());
        MemoryStore::open(&directory.path().join("memory.sqlite3"))
            .unwrap()
            .save(
                &scope,
                &SaveInput {
                    kind: super::super::model::MemoryKind::Decision,
                    title: "Retry backoff behavior".into(),
                    text: "Retry backoff behavior".into(),
                    files: vec!["src/retry_backoff.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let backed = automatic_hints(&conn, &scope, "retry backoff", 1).unwrap();
        assert_eq!(backed[0]["reason"], "relevant_memory");
        assert!(backed[0]["symbol"].is_null());
    }

    #[test]
    fn automatic_development_questions_follow_recorded_file_links() {
        let (directory, scope, conn) = fixture();
        let cases = [
            (
                "¿Dónde cambio la prioridad de los pendientes al abrir un chat?",
                "Prioridad de pendientes al abrir chat",
                vec![
                    ("src/memory/retrieval.rs", "latest_pending"),
                    ("src/memory/context.rs", "handle_with_ack"),
                ],
            ),
            (
                "¿Qué pasa si modifico cómo se filtran los archivos sensibles?",
                "Se filtran archivos sensibles con exclusiones actuales",
                vec![("src/memory/events.rs", "sensitive_target")],
            ),
            (
                "¿Qué tablas limpia la purga del proyecto?",
                "Tablas que limpia la purga del proyecto",
                vec![
                    ("src/memory/lifecycle.rs", "purge_project"),
                    ("src/memory/graph.rs", "purge"),
                    ("src/memory/graph_tests.rs", "purge_isolated"),
                ],
            ),
        ];
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        for (_, title, files) in &cases {
            for (path, name) in files {
                conn.execute(
                    "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                    params![scope.id(), path],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                    params![scope.id(), path, name, name],
                )
                .unwrap();
            }
            store
                .save(
                    &scope,
                    &SaveInput {
                        kind: super::super::model::MemoryKind::Decision,
                        title: (*title).into(),
                        text: (*title).into(),
                        files: files.iter().map(|(path, _)| (*path).into()).collect(),
                        ..SaveInput::default()
                    },
                )
                .unwrap();
        }
        publish(&conn, &scope, 1).unwrap();
        for (query, _, files) in cases {
            let hints = automatic_hints(&conn, &scope, query, 3).unwrap();
            let actual: BTreeSet<_> = hints
                .iter()
                .map(|hint| hint["path"].as_str().unwrap())
                .collect();
            let expected: BTreeSet<_> = files.iter().map(|(path, _)| *path).collect();
            assert_eq!(actual, expected, "{query}");
            assert!(hints.iter().all(|hint| hint["reason"] == "relevant_memory"));
        }
    }

    #[test]
    fn numeric_identifier_qualifiers_filter_siblings_and_preserve_mixed_names() {
        let (_directory, scope, conn) = fixture();
        let tx = conn.unchecked_transaction().unwrap();
        let mut definitions: Vec<_> = (0..1000)
            .map(|index| {
                (
                    format!("src/render/shard_{index:04}.rs"),
                    format!("renderer_shard_{index:04}"),
                )
            })
            .collect();
        definitions.extend(
            [
                (
                    "src/render/matrix_0042_0007.rs",
                    "renderer_shard_0042_partition_0007",
                ),
                (
                    "src/render/matrix_0042_0008.rs",
                    "renderer_shard_0042_partition_0008",
                ),
                ("src/render/unpadded_10.rs", "renderer_shard_10"),
                ("src/wire/v2_codec.rs", "decode_v2_packet"),
                ("src/wire/v3_codec.rs", "decode_v3_packet"),
                ("src/network/h2_dispatch.rs", "http2_request_parser"),
                ("src/network/h3_dispatch.rs", "http3_request_parser"),
                ("src/widget/compact.rs", "decode_widget42"),
                ("src/widget/padded.rs", "decode_widget0042"),
                ("src/mixed/http.rs", "HTTP2"),
                ("src/mixed/engine.rs", "engine0042"),
                ("src/mixed/model.rs", "gpt4o"),
                ("src/mixed/other_model.rs", "gpt4x"),
                ("src/mixed/unit.rs", "r2d2"),
            ]
            .into_iter()
            .map(|(path, name)| (path.to_owned(), name.to_owned())),
        );
        for (path, name) in definitions {
            tx.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,?,'function','fn()',1,3)",
                params![scope.id(), path, name, name],
            )
            .unwrap();
        }
        publish(&tx, &scope, 1).unwrap();
        tx.commit().unwrap();
        for query in [
            "change renderer shard 0042",
            "revisa renderer shard 0042",
            "show 10 files for renderer shard 0042",
            "muestra 10 archivos de renderer shard 0042",
        ] {
            let selected = context(&conn, &scope, query, 10, &|_| true).unwrap();
            let rows = selected["results"].as_array().unwrap();
            assert!(
                rows.iter()
                    .any(|row| row["path"] == "src/render/shard_0042.rs"),
                "{query}: {selected}"
            );
            assert!(
                rows.iter()
                    .all(|row| row["path"].as_str().unwrap().contains("0042")),
                "{query}: {selected}"
            );
            assert!(selected["examined_candidates"].as_u64().unwrap() < 10);
        }
        for (query, path) in [
            (
                "renderer shard 0042 partition 0007",
                "src/render/matrix_0042_0007.rs",
            ),
            (
                "renderer shard 0042 partition 0008",
                "src/render/matrix_0042_0008.rs",
            ),
            ("decode packet version 2", "src/wire/v2_codec.rs"),
            ("http2 request parser", "src/network/h2_dispatch.rs"),
            ("decode widget42", "src/widget/compact.rs"),
            ("decode widget0042", "src/widget/padded.rs"),
            (
                "show 10 files for renderer shard 10",
                "src/render/unpadded_10.rs",
            ),
            ("explain gpt4o", "src/mixed/model.rs"),
            ("explain GPT4O", "src/mixed/model.rs"),
            ("explain r2d2", "src/mixed/unit.rs"),
            ("explain engine0042", "src/mixed/engine.rs"),
            ("explain HTTP2", "src/mixed/http.rs"),
        ] {
            let selected = context(&conn, &scope, query, 10, &|_| true).unwrap();
            let rows = selected["results"].as_array().unwrap();
            if query != "http2 request parser" {
                assert_eq!(rows.len(), 1, "{query}: {selected}");
            }
            assert_eq!(rows[0]["path"], path, "{query}: {selected}");
            assert!(
                rows.iter()
                    .all(|row| row["path"] != "src/network/h3_dispatch.rs"),
                "{query}: {selected}"
            );
            if query == "explain GPT4O" {
                assert_eq!(rows[0]["reason"], "task_terms");
            }
        }
        for query in [
            "renderer shard 0042 partition 0999",
            "renderer shard 9999",
            "0042",
            "show 10 files",
            "saffron telescope 0042",
            "galaxia azafrán 0043",
            "explain gpt4z",
        ] {
            assert!(
                context(&conn, &scope, query, 10, &|_| true).unwrap()["results"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
        }
        let selected = context(
            &conn,
            &scope,
            "compare renderer_shard_0042 and renderer_shard_0043",
            10,
            &|_| true,
        )
        .unwrap();
        let paths: BTreeSet<_> = selected["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            BTreeSet::from(["src/render/shard_0042.rs", "src/render/shard_0043.rs"])
        );
        assert!(listing_counts("show 10 files for renderer shard 0042").contains("10"));
        assert!(listing_counts("show 10 files for renderer shard 10").is_empty());
        assert!(listing_counts("show10files").is_empty());
    }

    #[test]
    fn rebuild_cursor_pins_target_format_and_restarts_poisoned_legacy_progress() {
        let (directory, scope, conn) = fixture();
        let other_directory = tempfile::tempdir().unwrap();
        let other = Scope::resolve(other_directory.path()).unwrap();
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        store
            .save(
                &other,
                &SaveInput {
                    title: "Other cursor fixture".into(),
                    text: "Unrelated finding".into(),
                    ..SaveInput::default()
                },
            )
            .unwrap();
        drop(store);
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO codebase_state VALUES(?,1,NULL,0,NULL,'fixture',1,1,0)",
            [other.id()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO codebase_files VALUES(?,'src/other_scope.rs','fixture',NULL)",
            [other.id()],
        )
        .unwrap();
        tx.execute("INSERT INTO codebase_symbols VALUES(?,'src/other_scope.rs',0,'OtherMemorySession','OtherMemorySession','function','fn()',1,2)", [other.id()]).unwrap();
        publish(&tx, &other, 1).unwrap();
        tx.commit().unwrap();
        let rows = |sql: &str, project: &Scope| {
            let mut statement = conn.prepare(sql).unwrap();
            let columns = statement.column_count();
            statement
                .query_map([project.id()], |row| {
                    (0..columns)
                        .map(|column| row.get::<_, SqlValue>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let lexical = |project: &Scope| {
            rows(
                "SELECT path,ordinal,name_terms,qualified_terms,path_terms FROM codebase_fts WHERE project_id=? ORDER BY path,ordinal",
                project,
            )
        };
        // The fixture uses the independent full publisher; compare its complete
        // lexical payload against the restarted batched path, not its rowids.
        let oracle = lexical(&scope);
        let other_snapshot = || {
            [
                "SELECT rowid,* FROM codebase_fts WHERE project_id=? ORDER BY rowid",
                "SELECT * FROM codebase_fts_rows WHERE project_id=? ORDER BY path,document_id",
                "SELECT * FROM codebase_fts_counts WHERE project_id=?",
                "SELECT * FROM codebase_context_state WHERE project_id=?",
                "SELECT * FROM codebase_context_rebuild WHERE project_id=?",
            ]
            .into_iter()
            .map(|sql| rows(sql, &other))
            .collect::<Vec<_>>()
        };
        let other_before = other_snapshot();
        for (old_version, state_generation) in [(0, 1), (-2, 1), (-(VERSION + 1), 1), (-VERSION, 2)]
        {
            let tx = conn.unchecked_transaction().unwrap();
            begin_rebuild(&tx, &scope, "legacy-partial", 1).unwrap();
            tx.execute(
                "DELETE FROM codebase_fts_rows WHERE project_id=?",
                [scope.id()],
            )
            .unwrap();
            tx.execute("DELETE FROM codebase_fts WHERE project_id=?", [scope.id()])
                .unwrap();
            tx.execute("INSERT INTO codebase_fts VALUES(?,'src/poison.rs',0,'poisonlegacy','poisonlegacy','poisonlegacy')", [scope.id()]).unwrap();
            tx.execute(
                "INSERT INTO codebase_fts_rows VALUES(?,'src/poison.rs',?)",
                params![scope.id(), tx.last_insert_rowid()],
            )
            .unwrap();
            tx.execute("UPDATE codebase_context_rebuild SET phase=2,row_cursor=?,path_cursor='zzzz.rs',ordinal_cursor=99,documents=1 WHERE project_id=?",
                params![tx.last_insert_rowid(),scope.id()]).unwrap();
            tx.execute(
                "UPDATE codebase_context_state SET version=?,generation=? WHERE project_id=?",
                params![old_version, state_generation, scope.id()],
            )
            .unwrap();
            tx.commit().unwrap();
            let changes = conn.total_changes();
            assert!(!rebuild_pending(&conn, &scope, "legacy-partial", 1).unwrap());
            assert!(matches!(
                rebuild_batch(&conn, &scope, "legacy-partial", 1, 256, &|| false),
                Err(MemoryError::Conflict)
            ));
            assert_eq!(
                context(&conn, &scope, "CamelCaseDispatch", 10, &|_| true).unwrap()["state"],
                "needs_reindex"
            );
            assert_eq!(conn.total_changes(), changes);
            // A legacy cursor claiming completion must not bypass the pin either.
            conn.execute(
                "UPDATE codebase_context_rebuild SET phase=3 WHERE project_id=?",
                [scope.id()],
            )
            .unwrap();
            let changes = conn.total_changes();
            assert!(matches!(
                finish_rebuild(&conn, &scope, "legacy-partial", 1),
                Err(MemoryError::Conflict)
            ));
            assert_eq!(conn.total_changes(), changes);

            let tx = conn.unchecked_transaction().unwrap();
            begin_rebuild(&tx, &scope, "legacy-partial", 1).unwrap();
            assert_eq!(
                tx.query_row(
                    "SELECT version FROM codebase_context_state WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                -VERSION
            );
            assert_eq!(tx.query_row("SELECT phase,documents,row_cursor FROM codebase_context_rebuild WHERE project_id=?", [scope.id()], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?,row.get::<_,i64>(2)?))).unwrap(), (0,0,i64::MIN));
            tx.commit().unwrap();
            assert!(rebuild_pending(&conn, &scope, "legacy-partial", 1).unwrap());
            let mut complete = false;
            for _ in 0..16 {
                let tx = conn.unchecked_transaction().unwrap();
                let progress =
                    rebuild_batch(&tx, &scope, "legacy-partial", 1, 256, &|| false).unwrap();
                let cursor = tx.query_row("SELECT json_array(phase,row_cursor,path_cursor,ordinal_cursor,documents) FROM codebase_context_rebuild WHERE project_id=?", [scope.id()], |row| row.get::<_,String>(0)).unwrap();
                begin_rebuild(&tx, &scope, "legacy-partial", 1).unwrap();
                assert_eq!(tx.query_row("SELECT json_array(phase,row_cursor,path_cursor,ordinal_cursor,documents) FROM codebase_context_rebuild WHERE project_id=?", [scope.id()], |row| row.get::<_,String>(0)).unwrap(), cursor);
                tx.commit().unwrap();
                let changes = conn.total_changes();
                assert_eq!(
                    context(&conn, &scope, "CamelCaseDispatch", 10, &|_| true).unwrap()["state"],
                    "needs_reindex"
                );
                assert_eq!(conn.total_changes(), changes);
                if progress.complete {
                    complete = true;
                    break;
                }
            }
            assert!(complete);
            let tx = conn.unchecked_transaction().unwrap();
            finish_rebuild(&tx, &scope, "legacy-partial", 1).unwrap();
            tx.commit().unwrap();
            assert!(compatible(&conn, &scope, 1).unwrap());
            assert_eq!(lexical(&scope), oracle);
            assert_eq!(other_snapshot(), other_before);
            assert_eq!(conn.query_row("SELECT count(*) FROM codebase_fts_rows m LEFT JOIN codebase_fts f ON f.rowid=m.document_id WHERE m.project_id=? AND f.rowid IS NULL", [scope.id()], |row| row.get::<_,i64>(0)).unwrap(),0);
        }
    }

    #[test]
    fn legacy_delete_trigger_clears_rebuild_marker_and_only_its_project() {
        let (directory, scope, conn) = fixture();
        let other_directory = tempfile::tempdir().unwrap();
        let other = Scope::resolve(other_directory.path()).unwrap();
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        store
            .save(
                &other,
                &SaveInput {
                    title: "Other project fixture".into(),
                    text: "Unrelated finding".into(),
                    ..SaveInput::default()
                },
            )
            .unwrap();
        drop(store);
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO codebase_state VALUES(?,1,NULL,0,NULL,'fixture',1,1,0)",
            [other.id()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO codebase_files VALUES(?,'src/other_scope.rs','fixture',NULL)",
            [other.id()],
        )
        .unwrap();
        tx.execute("INSERT INTO codebase_symbols VALUES(?,'src/other_scope.rs',0,'other_scope','other_scope','function','fn()',1,2)", [other.id()]).unwrap();
        publish(&tx, &other, 1).unwrap();
        tx.execute_batch("DROP TRIGGER codebase_context_state_delete; DROP TRIGGER codebase_context_rebuild_delete;
            CREATE TRIGGER codebase_context_state_delete AFTER DELETE ON codebase_context_state
            BEGIN DELETE FROM codebase_fts WHERE project_id=old.project_id; END;") .unwrap();
        tx.commit().unwrap();
        let snapshot = || {
            conn.prepare("SELECT json_array(path,ordinal,name_terms,qualified_terms,path_terms) FROM codebase_fts WHERE project_id=? ORDER BY rowid").unwrap()
                .query_map([other.id()], |row| row.get::<_, String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        let before = snapshot();
        let tx = conn.unchecked_transaction().unwrap();
        begin_rebuild(&tx, &scope, "legacy-trigger-rebuild", 1).unwrap();
        assert!(rebuild_pending(&tx, &scope, "legacy-trigger-rebuild", 1).unwrap());
        assert!(finish_rebuild(&tx, &scope, "legacy-trigger-rebuild", 1).is_err());
        tx.execute(
            "DELETE FROM codebase_context_state WHERE project_id=?",
            [scope.id()],
        )
        .unwrap();
        for table in [
            "codebase_fts",
            "codebase_fts_rows",
            "codebase_fts_counts",
            "codebase_context_rebuild",
        ] {
            assert_eq!(
                tx.query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE project_id=?"),
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                0,
                "{table}"
            );
        }
        tx.commit().unwrap();
        assert_eq!(snapshot(), before);
        assert!(compatible(&conn, &other, 1).unwrap());
        // Explicit purge must also clean a marker whose context state is absent.
        conn.execute(
            "INSERT INTO codebase_context_rebuild VALUES(?,?,1,0,0,'',-2,0,0,0)",
            params![scope.id(), "orphan-marker"],
        )
        .unwrap();
        assert_eq!(purge(&conn, &scope).unwrap()["codebase_context_rebuild"], 1);
        assert_eq!(snapshot(), before);
    }

    #[test]
    fn digit_camel_boundaries_are_searchable_after_indexing() {
        let (_directory, scope, conn) = fixture();
        conn.execute(
            "UPDATE codebase_symbols SET name='DecodeV2Packet',qualified_name='DecodeV2Packet' WHERE project_id=? AND path='src/queue.rs'",
            [scope.id()],
        ).unwrap();
        publish(&conn, &scope, 1).unwrap();
        let result = context(&conn, &scope, "decode packet", 10, &|_| true).unwrap();
        assert_eq!(result["results"][0]["path"], "src/queue.rs");
        assert_eq!(result["results"][0]["name"], "DecodeV2Packet");
        assert_eq!(result["results"][0]["reason"], "task_terms");
    }

    #[test]
    fn matching_implementation_precedes_a_module_declaration_for_task_terms() {
        let (_directory, scope, conn) = fixture();
        for (path, name, kind) in [
            ("src/lib.rs", "packet_router", "module"),
            ("src/packet_router.rs", "dispatch_packet", "function"),
        ] {
            conn.execute(
                "INSERT INTO codebase_files VALUES(?,?,'fixture',NULL)",
                params![scope.id(), path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO codebase_symbols VALUES(?,?,0,?,? ,?,'declaration',1,2)",
                params![scope.id(), path, name, name, kind],
            )
            .unwrap();
        }
        publish(&conn, &scope, 1).unwrap();
        let task = context(&conn, &scope, "packet router", 10, &|_| true).unwrap();
        assert_eq!(task["results"][0]["path"], "src/packet_router.rs");
        assert_eq!(task["results"][1]["path"], "src/lib.rs");
        let exact = context(&conn, &scope, "packet_router", 10, &|_| true).unwrap();
        assert_eq!(exact["results"][0]["path"], "src/lib.rs");
        assert_eq!(exact["results"][0]["reason"], "exact_match");
    }

    #[test]
    fn unsafe_or_missing_memory_files_are_filtered_before_the_five_memory_limit() {
        let (directory, scope, conn) = fixture();
        let mut store = MemoryStore::open(&directory.path().join("memory.sqlite3")).unwrap();
        let valid = store
            .save(
                &scope,
                &SaveInput {
                    kind: super::super::model::MemoryKind::Decision,
                    title: "Prioridad de pendientes al abrir chat".into(),
                    text: "Prioridad pendientes chat nuevo".into(),
                    files: vec!["src/queue.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        for index in 0..5 {
            store
                .save(
                    &scope,
                    &SaveInput {
                        kind: super::super::model::MemoryKind::Decision,
                        title: "Prioridad pendientes chat nuevo".into(),
                        text: "Prioridad pendientes chat nuevo".into(),
                        files: vec![format!("missing/{index}.rs")],
                        ..SaveInput::default()
                    },
                )
                .unwrap();
        }
        let mixed = store
            .save(
                &scope,
                &SaveInput {
                    kind: super::super::model::MemoryKind::Decision,
                    title: "Prioridad pendientes chat nuevo".into(),
                    text: "Prioridad pendientes chat nuevo".into(),
                    files: vec![".env".into(), "src/queue.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let selected = context(
            &conn,
            &scope,
            "prioridad pendientes chat nuevo",
            10,
            &|path| path != ".env",
        )
        .unwrap();
        assert_eq!(selected["results"][0]["path"], "src/queue.rs");
        assert_eq!(
            selected["results"][0]["memory_refs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(selected["results"][0]["memory_refs"][0]["id"], valid.id);
        assert!(!selected.to_string().contains(&mixed.id));
    }

    #[test]
    fn missing_context_cache_never_creates_tables() {
        let directory = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(directory.path()).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        assert_eq!(
            context(&conn, &scope, "queue", 10, &|_| true).unwrap()["state"],
            "needs_reindex"
        );
        assert!(!exists(&conn, "codebase_fts").unwrap());
        assert!(context(&conn, &scope, "queue", 16, &|_| true).is_err());
    }

    #[test]
    fn exact_priority_and_independent_memory_counts_break_only_equal_evidence() {
        let mut candidates = BTreeMap::new();
        add(
            &mut candidates,
            json!({"path":"a.rs","reason":"exact_match"}),
            0,
            1000,
            0.0,
            GraphSeed::from_ordinal(Some(0)),
        );
        add(
            &mut candidates,
            json!({"path":"a.rs","reason":"relevant_memory"}),
            2,
            1000,
            0.0,
            GraphSeed::File,
        );
        add(
            &mut candidates,
            json!({"path":"b.rs","reason":"task_terms"}),
            2,
            700,
            0.0,
            GraphSeed::from_ordinal(Some(0)),
        );
        add(
            &mut candidates,
            json!({"path":"c.rs","reason":"task_terms"}),
            2,
            700,
            0.0,
            GraphSeed::from_ordinal(Some(0)),
        );
        for id in ["m1", "m2"] {
            candidates
                .get_mut("c.rs")
                .unwrap()
                .memory_refs
                .insert(id.into(), json!({"id":id}));
        }
        let mut rows: Vec<_> = candidates.values().collect();
        rows.sort_by(|a, b| order(a, b));
        assert_eq!(
            rows.iter()
                .map(|c| c.row["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["a.rs", "c.rs", "b.rs"]
        );
        assert_eq!(rows[0].row["reason"], "exact_match");
    }
}
