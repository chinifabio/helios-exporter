# helios-exporter

Prometheus exporter for Solarman V5 loggers (tested with Sofar G3 / ZCS Azzurro HYD inverters).

## Configuration

All options can be passed via CLI flags or environment variables:

| Flag | Environment variable | Default | Description |
| --- | --- | --- | --- |
| `--listen-addr` | `HELIOS_LISTEN_ADDR` | `0.0.0.0:9105` | HTTP metrics bind address |
| `--poll-interval-secs` | `HELIOS_POLL_INTERVAL_SECS` | `10` | Polling interval in seconds |
| `--logger-host` | `HELIOS_LOGGER_HOST` | *(required)* | Solarman logger IP or hostname |
| `--logger-port` | `HELIOS_LOGGER_PORT` | `8899` | Solarman logger TCP port |
| `--logger-serial` | `HELIOS_LOGGER_SERIAL` | *(auto-detected)* | Logger serial number |
| `--modbus-slave-id` | `HELIOS_MODBUS_SLAVE_ID` | `1` | Inverter Modbus slave ID |
| `--logger-timeout-secs` | `HELIOS_LOGGER_TIMEOUT_SECS` | `5` | TCP connect/read timeout in seconds |

## Docker Compose (Exporter + Prometheus + Grafana)

1. Set your logger IP and start the stack:

```bash
HELIOS_LOGGER_HOST=192.168.1.25 docker compose up -d --build
```

2. Endpoints:
   - Exporter: `http://localhost:9105/metrics`
   - Prometheus: `http://localhost:9090`
   - Grafana: `http://localhost:3000` (default `admin` / `admin`, pre-provisioned with the **Helios Solar Overview** dashboard)

## Kubernetes

Manifests are provided as a Kustomize bundle under `deploy/k8s/` (namespace `helios`):

1. Update `HELIOS_LOGGER_HOST` in `deploy/k8s/helios-exporter.yaml` and replace the placeholder credentials in `deploy/k8s/grafana.yaml`.
2. Deploy:

```bash
kubectl apply -k deploy/k8s
```

3. Port-forward Grafana to view the pre-loaded **Helios Solar Overview** dashboard:

```bash
kubectl -n helios port-forward svc/grafana 3000:3000
```

## Releases

GitHub Actions (`.github/workflows/release.yml`) triggers on tags matching `v*.*.*`, verifies the tag matches `version` in `Cargo.toml`, runs `fmt`/`clippy`/`test`, builds Linux `x86_64` and `aarch64` release tarballs, publishes multi-arch (`linux/amd64`, `linux/arm64`) images to `ghcr.io/chinifabio/helios-exporter`, and creates the GitHub Release.

To tag and release the current `Cargo.toml` version (e.g. `0.1.0` -> `v0.1.0`):

```bash
./scripts/release.sh --push
```
