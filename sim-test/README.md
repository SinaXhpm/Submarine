Test-only files for `.github/workflows/ios-simulator.yml`: they drive the app in Apple's
simulators on a GitHub Mac. Nothing here is part of the app. `page.js` is added to the page of
that one test build, and lets `run.mjs` ask it for its sizes.

Folding, turning and tapping the iPhone Duo's simulator is done by duoctl
(https://github.com/skarol/duoctl, MIT, pinned to a commit in the workflow).
