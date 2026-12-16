# Scripts de tareas — contrato para que la UI los pinte dinámicamente

Cualquier `.py` que viva en este directorio aparece automáticamente en la
pestaña **Tareas** del dashboard (kind «Script .py») con sus campos creados
**dinámicamente** a partir de su manifiesto. No hay que registrar nada ni
reiniciar el servidor: `/api/tasks/scripts` re-escanea este directorio en
cada petición.

## Resumen rápido (5 pasos)

1. Crea `scripts/miproceso.py` (solo biblioteca estándar) cumpliendo el
   contrato de CLI y salida de abajo.
2. Crea `scripts/miproceso.manifest.json` con los campos del formulario.
3. Pruébalo por CLI: `python3 scripts/miproceso.py --campo valor`.
4. Refresca el dashboard → Tareas → «Script .py»: el script sale en el
   dropdown con sus campos.
5. Documenta en `README.md` y `CHANGELOG.md` de la raíz.

## 1 · Ficheros

| Fichero | Obligatorio | Papel |
|---|---|---|
| `scripts/<nombre>.py` | sí | Script ejecutable (`#!/usr/bin/env python3`) |
| `scripts/<nombre>.manifest.json` | recomendado | Descriptor de campos para la UI |

Sin manifiesto el script **sigue funcionando** (sale en el dropdown sin
campos); un manifiesto con JSON inválido se ignora sin romper el listado.

## 2 · Manifiesto

```json
{
  "label": "Nombre legible que se muestra en el dropdown",
  "description": "Qué hace (se muestra como descripción)",
  "params": [
    {
      "name": "url",
      "label": "URL del sitio",
      "type": "url",
      "required": true,
      "placeholder": "https://ejemplo.com",
      "default": ""
    }
  ]
}
```

Reglas (las valida el motor al crear la tarea — 400 si no cumplen):

- `params[].name`: 1..30 chars, solo `[a-z0-9_-]`; se convierte en
  `--nombre` al invocar el script.
- Máximo **20 params** por script; cada valor ≤ **200 chars** (la UI ya
  limita con `maxLength`).
- `type`:
  - `text` (o cualquier otro valor): campo de texto.
  - `url`, `email`, `number`, `integer`: se pintan como `<input>` nativo de
    ese tipo en el navegador (validación automática de formato; en móvil,
    `number`/`integer` abren el teclado numérico).
  - `select` **con** `"options_from": "contacts"`: desplegable poblado con
    la libreta de contactos (`config/contacts.json`); el valor enviado es
    el **email** del contacto.
- `required: true` → la UI bloquea si viene vacío. Los param opcionales
  vacíos **no se envían** → tu `argparse` debe tener `default` para ellos.

## 3 · CLI

El motor ejecuta el script **sin shell** (argv-safe, valores con espacios o
comillas son seguros):

```
python3 scripts/<nombre>.py --param1 valor1 --param2 valor2 ...
```

## 4 · Salida y códigos de retorno

- `exit 0` = éxito; `exit != 0` = fallo.
- Imprime en stdout una **línea corta con el resultado** (esa línea llega al
  action log y a la notificación por correo). El detalle largo, a stderr.
- Sin interactividad: nada de `input()` ni prompts (no hay TTY).

## 5 · Notificación por correo

- **A nivel de tarea (recomendado):** en la UI, sección «✉ Notificar por
  correo» (credencial guardada + destinatario). El motor envía el resultado
  tras cada ejecución (best-effort: un fallo de envío no cambia el resultado).
- **Desde el script:** usa `hb_mail.py` (`send_mail(to, subject, body,
  config_id=None, html=...)`, también importable como librería). La
  contraseña se descifra en el servidor; el script **nunca** la ve.

## 6 · Seguridad y límites

- Se ejecuta con el usuario del servidor: guarda estado **dentro del
  proyecto** (`config/`, `logs/`), no en `/tmp` si debe persistir.
- No imprimas secretos en stdout (acaban en el action log).
- **Solo biblioteca estándar** (python3 del sistema; sin pip install).

## Ejemplos de referencia

- `check_website.py` — mínimo: un param requerido, exit 0/1, línea corta.
- `daily_digest.py` — param `select` de contactos + `hb_mail` + lee `config/`.
- `rss_watch.py` — varios params, estado en `config/`, correo opcional,
  gestión de sus propias fuentes (`--add-feed/--remove-feed`).

## Checklist de verificación

- [ ] `python3 scripts/<nombre>.py --param valor` → funciona, exit 0.
- [ ] Sin el requerido → error de argparse (exit 2) con mensaje claro.
- [ ] `python3 -m json.tool scripts/<nombre>.manifest.json` → JSON válido.
- [ ] Refrescar Tareas → el script sale en el dropdown con sus campos.
- [ ] «▶ Ejecutar ahora» → resultado en el action log (+ correo si activas
      la notificación).
