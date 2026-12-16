#!/usr/bin/env python3
"""Resumen del CHANGELOG por correo (con Ollama).

Lee CHANGELOG.md del proyecto y comprueba si hay entradas fechadas HOY
(en los encabezados «##»). Si las hay, toma las N secciones más recientes
y las resume con un modelo local de Ollama (por defecto ornith-1.5:9b);
si no las hay, envía un correo corto «Sin cambios hoy» sin llamar al
modelo. El correo sale vía hb_mail (credencial SMTP del servidor).

Solo biblioteca estándar. Contrato: exit 0 = éxito (una línea corta en
stdout); exit != 0 = fallo (detalle en stderr). Sin interactividad.

CLI:
  python3 scripts/changelog_summary.py --to correo [--model M] [--url U]
      [--entries N] [--config ID] [--file RUTA] [--dry-run]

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
OLLAMA_TIMEOUT = 600       # sg — carga en frío + generación puede tardar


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


# ── ollama ────────────────────────────────────────────────────────────────────

def _post_json(url, payload, timeout):
    req = urllib.request.Request(
        url, data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.load(r)


def ollama_check_model(base_url, model):
    """Comprueba que el modelo existe; si no, falla con la lista disponible."""
    try:
        with urllib.request.urlopen(base_url.rstrip("/") + "/api/tags", timeout=10) as r:
            tags = json.load(r)
    except (urllib.error.URLError, OSError) as e:
        fail("Ollama inalcanzable en %s (%s). ¿Está arrancado?" % (base_url, e))
    names = [m.get("name", "") for m in tags.get("models", [])]
    if model not in names and ("%s:latest" % model) not in names:
        fail("modelo '%s' no encontrado en Ollama. Disponibles: %s"
             % (model, ", ".join(names) or "(ninguno)"))


def ollama_summarize(base_url, model, changelog_text):
    system = ("Eres un asistente técnico que resume changelogs de software en "
              "español. Responde SOLO con el resumen, sin preámbulos ni "
              "comentarios adicionales.")
    user = ("Resume las siguientes entradas del changelog (de la más reciente a "
            "la más antigua) en español. Formato: una primera línea con un "
            "título breve y después entre 3 y 6 viñetas cortas que empiecen "
            "con '-'. Agrupa ideas relacionadas, omite detalles menores y no "
            "inventes nada.\n\n" + changelog_text)
    try:
        d = _post_json(base_url.rstrip("/") + "/api/chat", {
            "model": model,
            "stream": False,
            "keep_alive": "10m",
            "messages": [{"role": "system", "content": system},
                         {"role": "user", "content": user}],
            "options": {"temperature": 0.3},
        }, OLLAMA_TIMEOUT)
    except urllib.error.HTTPError as e:
        fail("Ollama devolvió HTTP %s al pedir el resumen (%s)" % (e.code, model))
    except (urllib.error.URLError, OSError) as e:
        fail("error de red con Ollama: %s" % e)
    except (ValueError, KeyError) as e:
        fail("respuesta inesperada de Ollama: %s" % e)
    summary = ((d.get("message") or {}).get("content") or "").strip()
    if not summary:
        fail("Ollama devolvió un resumen vacío (modelo %s)" % model)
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
        description="Resume el CHANGELOG con Ollama y lo envía por correo")
    p.add_argument("--to", required=True,
                   help="destinatario(s) separados por ',' o ';'")
    p.add_argument("--model", default="ornith-1.5:9b", help="modelo de Ollama")
    p.add_argument("--url", default="http://localhost:11434",
                   help="URL del servidor Ollama")
    p.add_argument("--entries", default="5",
                   help="nº de entradas más recientes a resumir (1-20)")
    p.add_argument("--config", default=None,
                   help="id de credencial SMTP (por defecto, la predeterminada)")
    p.add_argument("--file", default=os.path.join(ROOT, "CHANGELOG.md"),
                   help="ruta del changelog (por defecto, CHANGELOG.md del proyecto)")
    p.add_argument("--dry-run", action="store_true",
                   help="imprimir el resumen sin enviar correo")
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

    ollama_check_model(args.url, args.model)
    t0 = time.time()
    summary = ollama_summarize(args.url, args.model, changelog_text)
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
