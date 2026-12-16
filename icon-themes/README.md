# Thèmes d'icônes de NovaTerm

Ces thèmes ne sont **pas** inclus dans l'application. NovaTerm télécharge
`index.json`, puis seulement le manifeste du thème choisi, puis chaque icône au
moment où elle s'affiche (une seule fois : elle reste en cache).

## Format

Le format est celui des **thèmes d'icônes de VS Code** (icônes SVG ou PNG) :
un manifeste `.json` avec `iconDefinitions` (chaque icône et son `iconPath`),
`file`, `folder`, `folderExpanded`, `fileExtensions`, `fileNames`, `folderNames`,
`folderNamesExpanded`, `languageIds` et `light` (variantes pour les thèmes clairs).
Les thèmes à base de police (`fontCharacter`) ne sont pas pris en charge.

## Ajouter un thème au catalogue

1. Créer un dossier `icon-themes/<id>/` (id : minuscules, chiffres, `-`, `_`)
   avec le manifeste et les icônes, et sa licence.
2. L'ajouter à `index.json` :

   ```json
   { "id": "mon-theme", "name": "Mon thème", "url": "mon-theme/",
     "manifest": "chemin/vers/manifeste.json", "license": "MIT" }
   ```

`url` peut aussi être une adresse HTTPS complète. Un autre catalogue (votre
propre dépôt, par exemple) se règle dans Réglages → Mode développeur → Icônes des
fichiers → Avancé.

## Thème local, sans rien publier

Placer le dossier du thème dans le dossier de configuration :
`~/.config/novaterm/icon-themes/<id>/` (Linux), `%APPDATA%\novaterm\icon-themes\<id>\`
(Windows), `~/Library/Application Support/novaterm/icon-themes/<id>/` (macOS).
Il apparaît dans « Thèmes locaux ».

## Licences

- `material/` : [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme),
  licence MIT (voir `material/LICENSE`).
