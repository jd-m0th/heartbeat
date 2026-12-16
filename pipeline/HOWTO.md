# Pipeline de Documentación con Goose — HOWTO

## Descripción
Este pipeline automatiza el flujo de trabajo para procesar documentos en un directorio:
1. **Escaneo** — Recopila todos los archivos (`.md`, `.txt`, `.docx`, etc.) en la carpeta deseada
2. **Resumen** — Usa la extensión `summarize` de Goose para generar resúmenes ejecutivos
3. **Acciones** — Delegation a funciones específicas basadas en input del usuario

## Requisitos
- Goose instalado y configurado con provider activo (Ollama, ChatGPT, etc.)
- Extensión `summarize` habilitada (`GOOSE_MODE=smart_approve`)
- Carpeta con documentos al menos `.md` o `.txt`
- Rust/Cargo instalados si se usa el proyecto heartbeat como componente

## Arquitectura del Pipeline

```
┌──────────────┐    ┌──────────────┐    ┌──────────────┐
│  Scan Docs   │───►│ Summarize    │───►│ Delegate     │
│  (user input)│    │ (Goose ext.) │    │ (user input) │
└──────────────┘    └──────────────┘    └──────────────┘
       ↓                     ↓                    ↓
  Lista de archivos    Resumen ejecutivo      Función específica
                       por documento           (análisis, edición, etc.)
```

## Uso Paso a Paso

### Paso 1: Preparar la carpeta de documentos
```bash
mkdir -p /home/josedz/docs_to_process
cp /ruta/a/tus/archivos/*.md /home/josedz/docs_to_process/
```

### Paso 2: Cargar la receta del pipeline
Desde la interfaz de Goose:
```
load(source: "docs-pipeline")
```

O delegar directamente:
```
delegate(source: "docs-pipeline", 
         instructions: "procesa /home/josedz/docs_to_process/")
```

### Paso 3: Especificar la carpeta deseada
El pipeline preguntará (o usará default):
- **Input**: Ruta al directorio con documentos
- **Formatos soportados**: `.md`, `.txt`, `.rst`
- **Profundidad**: Recursivo por defecto

### Paso 4: Generar resúmenes automáticos
El pipeline ejecutará la extensión `summarize` para cada archivo:
```goose
For each document:
  summarize(path: "/ruta/al/archivo") → {title, summary, key_points}
```

Output generado en: `/home/josedz/heartbeat/pipeline/logs/summaries/`

### Paso 5: Delegation de funciones personalizadas
Después del resumen, el pipeline pedirá qué función deseas ejecutar:
- **Analizar estructura**: `analyze(path: "...", focus: "symbol_name")`
- **Editar contenido**: `edit(path: "...", before: "...", after: "...")`
- **Crear app**: `apps__create_app(prd: "...")`
- **Memoria**: `memory__remember_memory(category: "...", data: "...")`

### Paso 6: Revisar y decidir
El pipeline presenta un report final con:
- Lista de archivos procesados
- Resúmenes generados
- Funciones delegadas (según input del usuario)
- Resultados finales

## Parámetros Configurables

| Parámetro | Valor por defecto | Descripción |
|-----------|-------------------|-------------|
| `folder_path` | `/home/josedz/docs_to_process/` | Carpeta a escanear |
| `file_patterns` | `["*.md", "*.txt", "*.rst"]` | Extensiones a procesar |
| `recursive` | `true` | Escanear subdirectorios |
| `output_dir` | `/home/josedz/heartbeat/pipeline/logs/summaries/` | Donde guardar resúmenes |

## Logs y Salida
Cada ejecución genera:
- **Resumen individual**: `logs/summaries/<nombre_archivo>_summary.md`
- **Log de pipeline**: `logs/pipeline_<timestamp>.log`
- **Error log** (si aplica): `logs/pipeline_errors.log`

## Notas importantes
1. La extensión `summarize` debe estar habilitada en config.yaml
2. Los resúmenes son ejecutivos (~200-300 palabras por archivo)
3. El pipeline no modifica archivos originales — solo lectura
4. Para carpetas grandes (>50 archivos), procesa en lotes de 10
5. La delegación posterior depende del input del usuario (funciones Goose nativas)
