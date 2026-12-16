#!/usr/bin/env python3
"""Envia los logs de logs/ como adjuntos (.gz) y, si el envio sale bien,
los vacia (log activo) o borra (resto) localmente. No detiene heartbeat."""
import argparse
import fnmatch
import gzip
import os
import shutil
import sys
import tempfile
from datetime import date

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__))))
try:
    from hb_mail import send_mail
except ImportError:
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'scripts'))
    from hb_mail import send_mail

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LOGS = os.path.join(ROOT, "logs")
MAX_GZ = 7_500_000  # limite servidor: 8 MB c/u


def pid_alive():
    try:
        with open(os.path.join(LOGS, "heartbeat.pid")) as f:
            os.kill(int(f.read().strip()), 0)
        return True
    except (OSError, ValueError):
        return False


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--to", required=True)
    p.add_argument("--config", default="")
    p.add_argument("--pattern", default="*.log")
    p.add_argument("--dry-run", dest="dry_run", choices=["yes", "no"], default="no")
    a = p.parse_args()

    alive = pid_alive()
    files = sorted(f for f in os.listdir(LOGS)
                   if fnmatch.fnmatch(f, a.pattern)
                   and os.path.isfile(os.path.join(LOGS, f))
                   and os.path.getsize(os.path.join(LOGS, f)) > 0)
    if not files:
        print("Sin archivos que coincidan con '%s' en logs/ — nada que enviar." % a.pattern)
        return 0

    tmp = tempfile.mkdtemp(prefix="hb_logs_")
    keep, dropped, total_in = [], [], 0
    for name in files:
        src = os.path.join(LOGS, name)
        data = open(src, "rb").read()
        total_in += len(data)
        gz = os.path.join(tmp, name + ".gz")
        with open(gz, "wb") as f:
            f.write(gzip.compress(data, 6))
        if os.path.getsize(gz) <= MAX_GZ:
            keep.append((name, src, gz))
        else:
            dropped.append(name)

    kb = lambda n: "%.0f KB" % (n / 1024)
    if a.dry_run == "yes":
        print("Simulacro: %d archivo(s), %s -> %s. No se envio ni borro nada." %
              (len(keep), kb(total_in), kb(sum(os.path.getsize(g) for _, _, g in keep))))
        shutil.rmtree(tmp, ignore_errors=True)
        return 0

    subject = "Heartbeat: logs %s (%d archivo(s))" % (date.today().isoformat(), len(keep))
    body = ("Backup de logs de Heartbeat.\n\n" +
            "\n".join("  - %s (%s)" % (n, kb(os.path.getsize(s))) for n, s, _ in keep) +
            ("\n\nOmitidos por tamano: " + ", ".join(dropped) if dropped else "") +
            "\nComprimidos gzip. Si este correo llega, los locales se vaciaran/borraran.")
    ok, msg = send_mail(a.to, subject, body,
                        config_id=a.config or None,
                        attachments=[g for _, _, g in keep])
    if not ok:
        print("FALLO el envio (%s) — no se borro nada local." % msg)
        shutil.rmtree(tmp, ignore_errors=True)
        return 1

    trunc = borrados = 0
    for name, src, _ in keep:
        try:
            if alive and name == "heartbeat.log":
                open(src, "r+").close()  # truncar en sitio: el servidor (O_APPEND) sigue escribiendo
                trunc += 1
            else:
                os.unlink(src)
                borrados += 1
        except OSError as e:
            print("aviso: no se pudo limpiar %s (%s)" % (name, e), file=sys.stderr)
    shutil.rmtree(tmp, ignore_errors=True)
    print("OK: %d log(s) enviados (%s -> adjunto gzip); %d truncado(s), %d borrado(s)." %
          (len(keep), kb(total_in), trunc, borrados))
    return 0


if __name__ == "__main__":
    sys.exit(main())