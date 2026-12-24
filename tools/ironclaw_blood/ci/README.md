# The app's CI job, waiting for its place

`desktop-app.yml` belongs in `.github/workflows/`, in the place of `rune-app.yml`, which checks the archived app and fails without
it. GitHub takes a change to a workflow only from a sign-in that has the `workflow` permission; the one that published this
app had not. GitHub Actions are switched off for this repository, so neither file does anything until somebody turns them on.

```sh
gh auth refresh -h github.com -s workflow      # once, opens the browser
git mv -f tools/ironclaw_blood/ci/desktop-app.yml .github/workflows/desktop-app.yml
git rm .github/workflows/rune-app.yml tools/ironclaw_blood/ci/README.md
```
