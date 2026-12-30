"""Reúne en docs/LICENCIAS-TERCEROS.txt las licencias de las bibliotecas que van dentro del programa.

    python herramientas/licencias.py      (repetir si cambian las dependencias)
"""
import json, re, subprocess
from pathlib import Path

RAIZ = Path(__file__).resolve().parent.parent
arbol = subprocess.run(["cargo", "tree", "-p", "simplerec", "-e", "normal", "--target", "x86_64-pc-windows-msvc", "--prefix", "none", "-f", "{p}"],
                       cwd=RAIZ, capture_output=True, text=True, encoding="utf-8", check=True).stdout
usadas = {tuple(l.split()[:2]) for l in arbol.splitlines() if l.strip()}
meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1"], cwd=RAIZ, capture_output=True, text=True, encoding="utf-8", check=True).stdout)
textos, sin_texto = {}, []
for p in sorted(meta["packages"], key=lambda p: p["name"]):
    if (p["name"], "v" + p["version"]) not in usadas or p["source"] is None:
        continue
    quien = f'{p["name"]} {p["version"]} ({p["license"] or "ver texto"})'
    carpeta = Path(p["manifest_path"]).parent
    archivos = [f for f in sorted(carpeta.rglob("*")) if f.is_file() and len(f.relative_to(carpeta).parts) <= 2
                and re.match(r"(?i)(licen[sc]e|copying|notice|unlicense)", f.name) and f.suffix.lower() in ("", ".txt", ".md", ".mit", ".apache")]
    if p["name"].startswith(("slint", "i-slint")) or "slint" in p["name"]:
        archivos = []  # su licencia gratuita se cita en LICENCIAS.txt
    if not archivos:
        sin_texto.append(f'{quien}  {p["repository"] or ""}')
    for f in archivos:
        t = f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
        textos.setdefault(re.sub(r"\s+", " ", t), (t, []))[1].append(quien)
raya = "=" * 78
partes = ["Bibliotecas incluidas en SimpleRec y sus licencias."]
partes += [f"{raya}\n" + "\n".join(dict.fromkeys(q)) + f"\n{raya}\n\n{t}" for t, q in textos.values()]
partes.append(f"{raya}\nPublicadas sin el texto dentro; licencia indicada por su autor:\n{raya}\n\n" + "\n".join(sin_texto))
salida = RAIZ / "docs" / "LICENCIAS-TERCEROS.txt"
salida.write_text("\n\n".join(partes) + "\n", encoding="utf-8")
print(f"{len(usadas)} paquetes, {len(textos)} textos, {len(sin_texto)} sin texto, {salida.stat().st_size // 1024} KB")
