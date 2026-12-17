#!/usr/bin/env python3
"""Resumen del CHANGELOG por correo (con Unsloth Studio API).

Lee CHANGELOG.md del proyecto y comprueba si hay entradas fechadas HOY
(en los encabezados «##»). Si las hay, toma las N secciones más recientes
y las resume con el modelo cargado en Unsloth Studio (API local compatible
con OpenAI en http://127.0.0.1:8888/v1); si no las hay, envía un correo
corto «Sin cambios hoy» sin llamar al modelo. El correo sale vía hb_mail
(credencial SMTP del servidor).

La API key se lee de la variable de entorno UNSLOTH_API_KEY o, si no
existe, del fichero config/unsloth_api_key (no subir a git).

Solo biblioteca estándar. Contrato: exit 0 = éxito (una línea corta en
stdout); exit != 0 = fallo (detalle en stderr). Sin interactividad.

CLI:
  python3 scripts/changelog_summary.py --to correo [--model M] [--url U]
      [--entries N] [--config ID] [--file RUTA] [--dry-run] [--no-auto-load]

API key: variable de entorno UNSLOTH_API_KEY, o fichero
config/unsloth_api_key si la variable no existe (nunca en stdout).

`--dry-run` (solo CLI, no se expone en la UI) imprime el resumen y no
envía correo ni consume credenciales.
"""
import argparse
import html as html_mod
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from datetime import date

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from hb_mail import send_mail  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MAX_PROMPT_CHARS = 12000   # límite de changelog enviado al modelo
LLM_TIMEOUT = 600          # sg — carga en frío + generación puede tardar
LOAD_TIMEOUT = 900         # sg — máximo esperando a POST /v1/load
LOAD_RETRIES = 30          # reintentos ante 409 (Studio ocupado generando)
LOAD_RETRY_WAIT = 60       # sg entre reintentos de carga
MAX_TOKENS = 2048          # límite conservador de generación por respuesta


def fail(msg):
    """Fallo controlado: línea corta a stdout (action log) + detalle a stderr."""
    print("FALLO: %s" % msg)
    print("changelog_summary: %s" % msg, file=sys.stderr)
    sys.exit(1)


# ── parseo del changelog ──────────────────────────────────────────────────────

def parse_sections(text, n=None):
    """Devuelve las n primeras secciones '## ' (título + cuerpo);
    n=None → todas."""
    sections, cur = [], None
    for ln in text.splitlines():
        if ln.startswith("## "):
            if cur is not None:
                sections.append(cur)
            cur = {"heading": ln[3:].strip(), "body": []}
        elif cur is not None:
            cur["body"].append(ln)
    if cur is not None:
        sections.append(cur)
    return sections[:n] if n else sections


def heading_info(heading):
    """Extrae (fecha, título) de un encabezado tipo
    '[Unreleased] — 2026-12-15 · Script nuevo: `rss_watch.py`'."""
    m = re.search(r"(\d{4}-\d{2}-\d{2})", heading)
    fecha = m.group(1) if m else ""
    titulo = heading.split("·", 1)[-1].strip() if "·" in heading else heading
    return fecha, titulo


def latest_date(sections):
    """Fecha (YYYY-MM-DD) del encabezado más reciente que la tenga, o ''."""
    for s in sections:
        fecha, _ = heading_info(s["heading"])
        if fecha:
            return fecha
    return ""


def sections_to_text(sections):
    parts = []
    for s in sections:
        body = "\n".join(s["body"]).strip()
        parts.append("## %s\n%s" % (s["heading"], body))
    text = "\n\n".join(parts)
    if len(text) > MAX_PROMPT_CHARS:
        text = text[:MAX_PROMPT_CHARS] + "\n…(truncado)"
    return text


# ── Unsloth Studio API (compatible con OpenAI) ────────────────────────────────

def get_api_key():
    """API key desde UNSLOTH_API_KEY o, si no, de config/unsloth_api_key."""
    key = os.environ.get("UNSLOTH_API_KEY", "").strip()
    if key:
        return key
    try:
        with open(os.path.join(ROOT, "config", "unsloth_api_key"),
                  encoding="utf-8") as f:
            return f.read().strip()
    except OSError:
        return ""


def _request_json(url, payload=None, timeout=60, api_key=""):
    """GET (payload=None) o POST JSON con Bearer; devuelve dict."""
    headers = {"Content-Type": "application/json"}
    if api_key:
        headers["Authorization"] = "Bearer %s" % api_key
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(url, data=data, headers=headers)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.load(r)


def unsloth_load_model(base_url, model, api_key):
    """Carga el modelo en Unsloth Studio (POST /v1/load). La petición
    bloquea hasta que el modelo está listo. Devuelve los segundos que
    tardó; falla de forma controlada si Studio no puede cargarlo."""
    payload = {"model_path": model, "use_saved_settings": True}
    print("changelog_summary: modelo '%s' no cargado; pidiendo carga a "
          "Unsloth Studio (puede tardar varios minutos)..." % model,
          file=sys.stderr)
    for intento in range(1, LOAD_RETRIES + 1):
        try:
            _request_json(base_url.rstrip("/") + "/load", payload,
                          timeout=LOAD_TIMEOUT, api_key=api_key)
            return
        except urllib.error.HTTPError as e:
            detalle = ""
            try:
                detalle = e.read().decode("utf-8", "replace")[:200].strip()
            except Exception:
                pass
            if e.code == 409 and intento < LOAD_RETRIES:
                # Studio ocupado generando: reintentar cada LOAD_RETRY_WAIT s
                print("changelog_summary: Studio ocupado (409); reintento %d/%d "
                      "en %ds..." % (intento, LOAD_RETRIES, LOAD_RETRY_WAIT),
                      file=sys.stderr)
                time.sleep(LOAD_RETRY_WAIT)
                continue
            if e.code == 409:
                fail("Unsloth Studio sigue ocupado tras %d intentos (60s cada "
                     "uno): hay una generación en curso y no puede cargar '%s'"
                     "%s" % (LOAD_RETRIES, model,
                             (" — " + detalle) if detalle else ""))
            fail("Unsloth Studio no pudo cargar '%s' (HTTP %s)%s"
                 % (model, e.code, (" — " + detalle) if detalle else ""))
        except (urllib.error.URLError, OSError) as e:
            fail("error cargando '%s' en Unsloth Studio (timeout %ds?): %s"
                 % (model, LOAD_TIMEOUT, e))


def unsloth_check(base_url, model, api_key, auto_load=True):
    """Comprueba conectividad, autenticación y que el modelo está disponible.
    Si está descargado pero no cargado y auto_load, lo carga vía POST
    /v1/load antes de devolver el control."""
    try:
        d = _request_json(base_url.rstrip("/") + "/models",
                          timeout=10, api_key=api_key)
    except urllib.error.HTTPError as e:
        if e.code == 401:
            fail("Unsloth Studio rechazó la API key (401). Configura "
                 "UNSLOTH_API_KEY o config/unsloth_api_key")
        fail("Unsloth Studio devolvió HTTP %s en /v1/models" % e.code)
    except (urllib.error.URLError, OSError) as e:
        fail("Unsloth Studio inalcanzable en %s (%s). ¿Está arrancado?"
             % (base_url, e))
    models = d.get("data", [])
    ids = [m.get("id", "") for m in models]
    if model not in ids:
        fail("modelo '%s' no existe en Unsloth Studio. Disponibles: %s"
             % (model, ", ".join(ids) or "(ninguno)"))
    # /v1/models lista TODOS los descargados: comprobar además que el
    # pedido está CARGADO (si no, chat/completions responde 400)
    cargados = [m.get("id", "") for m in models if m.get("loaded")]
    if not any(m.get("id") == model and m.get("loaded") for m in models):
        if not auto_load:
            fail("modelo '%s' descargado pero NO cargado en Unsloth Studio "
                 "(cargado ahora: %s). Cárgalo en Studio, quita "
                 "--no-auto-load o pasa --model %s"
                 % (model, ", ".join(cargados) or "ninguno",
                    cargados[0] if cargados else "<id-del-modelo-cargado>"))
        t0 = time.time()
        unsloth_load_model(base_url, model, api_key)
        # re-verificar: si tras el POST sigue sin estar cargado, fallar
        try:
            d = _request_json(base_url.rstrip("/") + "/models",
                              timeout=10, api_key=api_key)
        except (urllib.error.URLError, OSError, ValueError):
            d = {"data": []}
        if not any(m.get("id") == model and m.get("loaded")
                   for m in d.get("data", [])):
            fail("POST /v1/load terminó pero '%s' sigue sin estar cargado" % model)
        print("changelog_summary: modelo '%s' cargado en %.1fs"
              % (model, time.time() - t0), file=sys.stderr)


def unsloth_summarize(base_url, model, changelog_text, api_key):
    system = ("Eres un asistente técnico que resume changelogs de software en "
              "español. Responde SOLO con el resumen, sin preámbulos ni "
              "comentarios adicionales.")
    user = ("Resume las siguientes entradas del changelog (de la más reciente a "
            "la más antigua) en español. Formato: una primera línea con un "
            "título breve y después entre 3 y 6 viñetas cortas que empiecen "
            "con '-'. Agrupa ideas relacionadas, omite detalles menores y no "
            "inventes nada.\n\n" + changelog_text)
    try:
        d = _request_json(base_url.rstrip("/") + "/chat/completions", {
            "model": model,
            "messages": [{"role": "system", "content": system},
                         {"role": "user", "content": user}],
            "temperature": 0.3,
            "max_tokens": MAX_TOKENS,
        }, timeout=LLM_TIMEOUT, api_key=api_key)
    except urllib.error.HTTPError as e:
        detalle = ""
        try:
            detalle = e.read().decode("utf-8", "replace")[:200].strip()
        except Exception:
            pass
        fail("Unsloth Studio devolvió HTTP %s al pedir el resumen (%s)%s"
             % (e.code, model, (" — " + detalle) if detalle else ""))
    except (urllib.error.URLError, OSError) as e:
        fail("error de red con Unsloth Studio: %s" % e)
    except (ValueError, KeyError, IndexError) as e:
        fail("respuesta inesperada de Unsloth Studio: %s" % e)
    try:
        summary = (d["choices"][0]["message"].get("content") or "").strip()
    except (KeyError, IndexError, TypeError):
        fail("respuesta sin 'choices[0].message.content' de Unsloth Studio")
    if not summary:
        fail("Unsloth Studio devolvió un resumen vacío (modelo %s)" % model)
    return summary


# ── destinatarios (libreta de contactos) ──────────────────────────────────

def load_contacts():
    try:
        with open(os.path.join(ROOT, "config", "contacts.json"), encoding="utf-8") as f:
            data = json.load(f)
        return data if isinstance(data, list) else []
    except (OSError, ValueError):
        return []


def resolve_recipients(raw):
    """Cada token de --to puede ser un correo exacto o un nombre de la libreta
    (mismo comportamiento que rss_watch.py). Devuelve lista de emails."""
    contacts = load_contacts()
    by_email = {c.get("email", "").lower(): c for c in contacts if c.get("email")}
    by_name = {}
    for c in contacts:
        n = (c.get("name") or "").strip().lower()
        if n:
            by_name.setdefault(n, c)
    emails, seen = [], set()
    for tok in re.split(r"[;,]", raw or ""):
        tok = tok.strip().lower()
        if not tok:
            continue
        if tok in by_email:
            e = by_email[tok]["email"]
        elif tok in by_name:
            e = by_name[tok]["email"]
        else:
            e = tok
        k = e.lower()
        if k not in seen:
            seen.add(k)
            emails.append(e)
    return emails[:20]


# ── HTML del correo ───────────────────────────────────────────────────────────

def to_html(summary, n, model):
    out, in_list = [], False
    for ln in summary.splitlines():
        s = ln.strip()
        m = re.match(r"^[-*·•]\s+(.*)$", s)
        if m:
            if not in_list:
                out.append("<ul>")
                in_list = True
            out.append("<li>%s</li>" % html_mod.escape(m.group(1)))
        else:
            if in_list:
                out.append("</ul>")
                in_list = False
            if s:
                out.append("<p>%s</p>" % html_mod.escape(s))
    if in_list:
        out.append("</ul>")
    head = "<p><b>Resumen de las %d entradas más recientes del CHANGELOG</b> " \
           "(generado con %s):</p>" % (n, html_mod.escape(model))
    return "<html><body>%s%s</body></html>" % (head, "\n".join(out))


# ── main ──────────────────────────────────────────────────────────────────────

def main():
    p = argparse.ArgumentParser(
        description="Resume el CHANGELOG con la API de Unsloth Studio y lo "
                    "envía por correo")
    p.add_argument("--to", required=True,
                   help="destinatario(s) separados por ',' o ';'")
    p.add_argument("--model", default="Qwen4-35B-A3B-abliterated-Mix-31G",
                   help="identificador del modelo en Unsloth Studio")
    p.add_argument("--url", default="http://127.0.0.1:8888/v1",
                   help="base URL de la API de Unsloth Studio (OpenAI-compatible)")
    p.add_argument("--entries", default="5",
                   help="nº de entradas más recientes a resumir (1-20)")
    p.add_argument("--config", default=None,
                   help="id de credencial SMTP (por defecto, la predeterminada)")
    p.add_argument("--file", default=os.path.join(ROOT, "CHANGELOG.md"),
                   help="ruta del changelog (por defecto, CHANGELOG.md del proyecto)")
    p.add_argument("--dry-run", action="store_true",
                   help="imprimir el resumen sin enviar correo")
    p.add_argument("--no-auto-load", action="store_true",
                   help="no cargar el modelo si está descargado pero sin "
                        "cargar (por defecto se carga vía POST /v1/load)")
    args = p.parse_args()

    try:
        n = int(args.entries)
    except ValueError:
        fail("--entries debe ser un entero (recibido: '%s')" % args.entries)
    if not 1 <= n <= 20:
        fail("--entries debe estar entre 1 y 20 (recibido: %d)" % n)

    if not os.path.isfile(args.file):
        fail("no existe el changelog: %s" % args.file)
    with open(args.file, encoding="utf-8") as f:
        content = f.read()

    all_sections = parse_sections(content)
    if not all_sections:
        fail("el changelog no tiene secciones '## ' que resumir")

    # ── ¿hubo cambios hoy? (fecha en algún encabezado «##») ──
    hoy = date.today().isoformat()
    fechas_hoy = [s for s in all_sections
                  if heading_info(s["heading"])[0] == hoy]
    if not fechas_hoy:
        ultima = latest_date(all_sections) or "sin fecha"
        asunto = "Sin cambios hoy — CHANGELOG (%s)" % hoy
        if args.dry_run:
            print("Sin cambios hoy en el CHANGELOG (última entrada: %s)"
                  % ultima)
            print("(dry-run: no se envió correo)", file=sys.stderr)
            return
        cuerpo = ("Sin cambios hoy en el CHANGELOG "
                  "(última entrada: %s)." % ultima)
        ok, msg = send_mail(
            ",".join(resolve_recipients(args.to)), subject=asunto,
            body=cuerpo, config_id=args.config or None,
            html=("<p><b>Sin cambios hoy</b> en el CHANGELOG "
                  "(última entrada: %s).</p>" % html_mod.escape(ultima)))
        if not ok:
            fail("no se pudo enviar el correo: %s" % msg)
        print("Sin cambios hoy en el CHANGELOG (última entrada: %s) — "
              "avisado por correo" % ultima)
        return

    sections = all_sections[:n]
    changelog_text = sections_to_text(sections)
    fechas = [heading_info(s["heading"])[0] for s in sections]
    fechas = [f for f in fechas if f]
    print("changelog_summary: %d secciones, %d chars para el modelo"
          % (len(sections), len(changelog_text)), file=sys.stderr)

    api_key = get_api_key()
    if not api_key:
        fail("falta la API key: exporta UNSLOTH_API_KEY o crea "
             "config/unsloth_api_key")
    unsloth_check(args.url, args.model, api_key, auto_load=not args.no_auto_load)
    t0 = time.time()
    summary = unsloth_summarize(args.url, args.model, changelog_text, api_key)
    print("changelog_summary: resumen generado en %.1fs" % (time.time() - t0),
          file=sys.stderr)

    if args.dry_run:
        print(summary)
        print("(dry-run: no se envió correo)", file=sys.stderr)
        print("Resumen generado (dry-run, %d entradas, modelo %s)"
              % (len(sections), args.model))
        return

    recipients = resolve_recipients(args.to)
    if not recipients:
        fail("--to no indic ningún destinatario válido")
    fecha_str = fechas[0] if fechas else date.today().isoformat()
    subject = "Resumen del CHANGELOG — %s (%d entradas)" % (fecha_str, len(sections))
    ok, msg = send_mail(",".join(recipients), subject=subject, body=summary,
                         config_id=args.config or None,
                         html=to_html(summary, len(sections), args.model))
    if not ok:
        fail("no se pudo enviar el correo: %s" % msg)
    print("Resumen del CHANGELOG (%d entradas, modelo %s) enviado a %s"
          % (len(sections), args.model, ",".join(recipients)))


if __name__ == "__main__":
    main()
