# Production web client: static SPA served by unprivileged nginx.
#
# Build context is the repository root (the client imports shared modules from
# ../shared). The gateway owns TLS, security headers, and API routing; this
# image only serves the built SPA and never proxies /api, /metrics, or docs.

# Debian (glibc) builder: Vite's lightningcss native module is resolved for the
# lockfile's glibc build, which musl images do not install.
FROM node:22-bookworm-slim AS builder

WORKDIR /repo/desktop

COPY desktop/package.json desktop/package-lock.json ./
RUN npm ci --no-audit --no-fund

COPY shared/ /repo/shared/
COPY desktop/ ./

# Empty (default) builds the SPA for same-origin requests through the gateway.
ARG VITE_API_BASE_URL=""
ENV VITE_API_BASE_URL=${VITE_API_BASE_URL}

RUN npm run build

FROM nginxinc/nginx-unprivileged:1.31-alpine AS runtime

# Pull Alpine security updates on top of the base image; the upstream image is
# only rebuilt periodically, while the nginx branch receives patches in between.
USER root
RUN apk upgrade --no-cache
USER 101

COPY deploy/web/nginx.conf /etc/nginx/conf.d/default.conf
COPY --from=builder /repo/desktop/dist /usr/share/nginx/html

EXPOSE 8080

HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:8080/healthz || exit 1
