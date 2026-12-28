# Pinned, operator-approved isolated Playwright browser runner image (#371).
# Runs with `--network none --cap-drop ALL --read-only` against a local loopback fixture app
# started inside the container; non-browser profiles do not require this image or any browser.
FROM docker.io/library/node:24.22.2-slim@sha256:c86ecead9e55a5210ac1727de38a4ca840bf03dcaf34dc9749addbf383b1920c

ENV PLAYWRIGHT_BROWSERS_PATH=/opt/ms-playwright \
    NODE_PATH=/opt/sych-browser/node_modules \
    NPM_CONFIG_UPDATE_NOTIFIER=false

WORKDIR /opt/sych-browser

# Install pinned playwright-core and Chromium headless shell with minimal OS dependencies.
# hadolint ignore=DL3008,DL3016
RUN npm install --no-save --omit=dev playwright-core@1.65.1 \
    && /opt/sych-browser/node_modules/.bin/playwright-core install --with-deps chromium-headless-shell \
    && rm -rf /var/lib/apt/lists/* /root/.npm \
    && useradd --system --uid 10001 --home-dir /tmp --shell /usr/sbin/nologin sych-browser \
    && chown -R 10001:10001 /opt/sych-browser /opt/ms-playwright

COPY crates/sych-adapters/src/execution/typed_checks/playwright_runner.mjs \
     crates/sych-adapters/src/execution/typed_checks/playwright_steps.mjs \
     /opt/sych-browser/

USER 10001
WORKDIR /tmp
ENTRYPOINT ["node", "/opt/sych-browser/playwright_runner.mjs"]
