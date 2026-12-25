Fix Fiber ticket #6084: nightly release-list requests to the GitHub API should send GITHUB_TOKEN as an Authorization Bearer header when nonempty. Do not put the token in curl arguments; use curl -H @- and stdin. Do not send it to a --base-url list or any archive download. Unset and empty tokens keep the old behavior. Edit scripts/install.sh.

Work in /app. Run `eval-check` to check your work; it prints a single pass or fail line. The final verdict uses separate tests.
