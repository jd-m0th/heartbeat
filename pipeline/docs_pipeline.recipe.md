## docs-pipeline (recipe)

### Objetivo
Procesar documentos en un directorio especificado por el usuario mediante un pipeline de 3 fases:
1. **Escaneo** — Recopilar todos los archivos en la carpeta deseada
2. **Resumen** — Usar la extensión `summarize` de Goose para generar resúmenes ejecutivos
3. **Delegation** — Delegar funciones específicas según input del usuario

### Parámetros de entrada
- `folder_path` (string, requerido): Ruta al directorio con documentos a procesar
- `file_patterns` (lista, opcional): `["*.md", "*.txt", "*.rst"]`
- `recursive` (bool, default true): Escanear subdirectorios

### Fase 1: Escaneo de archivos

#### 1.1 Validar carpeta
Verificar que el directorio existe y es accesible:
```bash
ls -la {{ folder_path }}
```

#### 1.2 Recopilar archivos
Para cada patrón en `file_patterns`:
```bash
find {{ folder_path }} -name "{{ pattern }}" -type f
```

Guardar la lista de archivos encontrados en memoria con tag `docs_pipeline_scanned`.

### Fase 2: Resumen con extensión summarize

#### 2.1 Procesar cada archivo
Para cada archivo encontrado en Fase 1:
- Llamar a la herramienta `summarize` (extensión Goose):
```
For each document in scanned_files:
  summarize(path: "{{ document_path }}") → {
    title: string,
    summary: string,
    key_points: list<string>
  }
```

#### 2.2 Guardar resúmenes generados en directorio temporal
```bash
mkdir -p /tmp/pipeline_summaries_{{ timestamp }}/
# Para cada resumen generado, guardar como:
# /tmp/pipeline_summaries_{{ timestamp }}/<nombre_archivo>_summary.md
```

### Fase 3: Delegation según input del usuario

#### 3.1 Presentar report al usuario
Mostrar al usuario un resumen estructurado con:
- Total de archivos procesados
- Lista de resúmenes generados (título + puntos clave por archivo)

#### 3.2 Solicitar función a delegar
Preguntar al usuario qué acción desea realizar con los documentos:
```
¿Qué deseas hacer con estos documentos? Opciones:
1. Analizar estructura específica → analyze extension
2. Editar contenido específico → edit tool
3. Crear app basado en documentos → apps__create_app
4. Guardar en memoria → memory__remember_memory
5. Otra función personalizada
```

#### 3.3 Ejecutar función delegada
Según la opción del usuario:

**Opción 1 — Analizar estructura:**
```goose
analyze(path: "{{ document_path }}", focus: "symbol_name")
```

**Opción 2 — Editar contenido:**
```goose
edit(path: "{{ file_path }}", before: "{{ old_text }}", after: "{{ new_text }}")
```

**Opción 3 — Crear app:**
```goose
apps__create_app(prd: "{{ prd_based_on_documents }}")
```

**Opción 4 — Guardar en memoria:**
```goose
memory__remember_memory(
  category: "docs_pipeline",
  data: "{{ summary_or_insight }}",
  tags: ["documents", "{{ timestamp }}"]
)
```

### Output final del pipeline
- **Resúmenes individuales**: `/tmp/pipeline_summaries_{{ timestamp }}/<archivo>_summary.md`
- **Report consolidado**: Lista de archivos + resúmenes + acciones delegadas
- **Log en /home/josedz/goose/log.md**:
  ```
  ## [TIMESTAMP]
  - **Pipeline docs-pipeline ejecutado**
  - Archivos procesados: N
  - Carpeta origen: {{ folder_path }}
  - Resúmenes generados: ✅ (guardados en /tmp/pipeline_summaries_{{ timestamp }})
  - Acción delegada por usuario: [función]
  - Resultado de la acción: [éxito/fracaso + detalles]
  ```

### Restricciones
- No modificar archivos originales — solo lectura durante todo el pipeline
- Si `summarize` falla para un archivo, continuar con los siguientes y registrar error
- Para carpetas >50 archivos, procesar en lotes de 10 por vez
- Siempre validar que el directorio existe antes de escanear

### Manejo de errores
- **Carpeta no encontrada**: Solicitar al usuario una ruta válida
- **Archivo sin formato soportado**: Saltar y continuar con el siguiente
- **Error en summarize**: Registrar error, continuar con archivo siguiente
- **Input inválido para delegación**: Preguntar de nuevo al usuario
