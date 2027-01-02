<p align="center"><img src=".github/readme/banner.pl.svg" alt="eos-redoxfs: System plików E-OS" width="100%"></p>

![fork of: redox-os/redoxfs](.github/readme/fork.svg) ![license: MIT](.github/readme/license.svg) ![branch: master](.github/readme/branch.svg)

[**E-OS**](https://gitlab.com/E-ForgeDev/e-os) · [**Upstream**](https://gitlab.redox-os.org/redox-os/redoxfs) · [**English**](README.md)

System plików z kopiowaniem przy zapisie i opcjonalnym szyfrowaniem całego dysku.

## Miejsce w systemie

```text
sterownik dysku → eos-redoxfs → pliki
```

## Co zmieniliśmy i dlaczego

| Obszar | Zmiana | Po co |
|---|---|---|
| Zanik prądu | Zapisy mają ustaloną kolejność i opróżniają pamięć dysku, a kilka zmian dzieli jedno opróżnienie | Dysk pozostaje spójny, bez dużej utraty szybkości |
| Katalogi | Podział dużego katalogu zachowuje każdy wpis | Pliki nie znikają |
| Skracanie plików | Usunięta część jest czyszczona, a miejsce zwalniane | Stare dane nie wracają |
| Szyfrowanie | AES-XTS korzysta z instrukcji procesora na aarch64 | Zaszyfrowany dysk działa szybciej |

To najważniejsze zmiany. Wszystko, co dodaliśmy, jest w [historii gałęzi `master`](https://gitlab.com/E-ForgeDev/eos-redoxfs/-/commits/master).

## Budowa

Buduje je główne repozytorium jako część systemu, według [`recipes/core/redoxfs/recipe.toml`](https://gitlab.com/E-ForgeDev/e-os/-/blob/main/recipes/core/redoxfs/recipe.toml):

```sh
git clone https://gitlab.com/E-ForgeDev/e-os.git && cd e-os
bash scripts/eos-build.sh x86_64
```

---

[Zgłoś lukę w zabezpieczeniach](https://gitlab.com/E-ForgeDev/e-os/-/blob/main/SECURITY.md) · MIT, jak upstream · Rozwijane na GitLabie, kopia na GitHubie
