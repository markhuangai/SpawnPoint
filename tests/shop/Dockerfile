ARG RUNTIME=spawnpoint:local
FROM node:24-trixie-slim AS node
FROM ${RUNTIME}
COPY --from=node /usr/local/bin/node /usr/local/bin/
COPY --from=node /usr/local/lib/node_modules/npm /opt/npm
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/browsers NODE_PATH=/opt/tools/node_modules
WORKDIR /opt/tools
RUN apt-get update && apt-get install -y --no-install-recommends git \
 && node /opt/npm/bin/npm-cli.js install --ignore-scripts --no-audit @playwright/test@1.65.1 \
 && ./node_modules/.bin/playwright install --with-deps --only-shell chromium \
 && chmod -R a+rX /opt/browsers
ENV PATH=/opt/tools/node_modules/.bin:$PATH
COPY app.js cart.spec.js playwright.config.js /opt/shop/
WORKDIR /
