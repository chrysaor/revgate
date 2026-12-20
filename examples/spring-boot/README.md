# revgate with an unchanged Spring Boot app

This example attaches revgate to a Spring Boot app whose code knows nothing of OpenTelemetry or revgate. The OpenTelemetry Java agent records the SERVER spans and captures the `x-revgate-run-id` request header. An OpenTelemetry Collector copies the header to the span attribute `revgate.run_id`, which `revgate compare` reads. [`docs/collector.md`](../../docs/collector.md) explains each step and the facts behind it.

```text
revgate send --> app + Java agent --OTLP/HTTP--> Collector (transform) --> imbhd <-- revgate compare
```

The app stands in for an existing service: one controller, Spring Web MVC, and no tracing dependency. `GET /checkout?i=<n>` answers 500 when `n % 100 < FAIL_PERCENT`, 200 otherwise, and 400 without a valid `n`, like `examples/checkout`. `FAIL_PERCENT` is an integer from 0 to 100 and defaults to 0. `GET /healthz` answers 200.

## Files

| File | What it is |
| --- | --- |
| `src/main/java/example/CheckoutApplication.java` | The app. |
| `build.gradle.kts`, `settings.gradle.kts` | Spring Boot 4.2.0 with `spring-boot-starter-webmvc`. No Gradle wrapper. |
| `Dockerfile` | Builds the jar with Gradle 9.2.1 on JDK 25, downloads the Java agent 2.34.0 from Maven Central, checks its SHA-256, and runs the jar on the Temurin 25 JRE with the agent. |
| `collector.yaml` | A Collector for Docker: OTLP/HTTP in, the `transform` processor, OTLP/HTTP out to `imbhd`. |

The image sets these variables, and the deployment sets the rest:

| Variable | Value in the image | Why |
| --- | --- | --- |
| `JAVA_TOOL_OPTIONS` | `-javaagent:/opt/opentelemetry-javaagent.jar` | Attaches the agent without changing the start command. |
| `OTEL_INSTRUMENTATION_HTTP_SERVER_CAPTURE_REQUEST_HEADERS` | `x-revgate-run-id` | Records the run ID header in every SERVER span. |
| `OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` | `none` | The Collector here has only a traces pipeline. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | not set | The Collector, such as `http://collector:4318`. |
| `OTEL_SERVICE_NAME` | not set | Any name. revgate does not read it. |
| `OTEL_RESOURCE_ATTRIBUTES` | not set | Outside Kubernetes, `k8s.namespace.name`, `k8s.deployment.name`, and `k8s.pod.label.pod-template-hash`. In a cluster, the `k8s_attributes` processor of the Collector adds them. |

## Run it in Kubernetes

[`deploy/kind/collector.yaml`](../../deploy/kind/collector.yaml) deploys this image as the Deployment `checkout-java`, with a Collector that runs the `k8s_attributes` and `transform` processors. The Deployment sets no OpenTelemetry resource attribute and reads no label through the Downward API. `scripts/verify-kind collector` builds the image, deploys both, and runs the journey `kind-collector`.

## Run it with Docker

Outside Kubernetes no processor knows the Pod, so each container names its revision in `OTEL_RESOURCE_ATTRIBUTES`. The two containers stand in for two revisions of one Deployment.

```sh
docker build -t revgate-spring-example:dev examples/spring-boot
docker network create revgate-example
docker run -d --rm --name imbhd --network revgate-example -p 127.0.0.1:4318:4318 ghcr.io/moriyoshi/imbh:0.9.0
docker create --rm --name collector --network revgate-example otel/opentelemetry-collector-contrib:0.165.0
docker cp examples/spring-boot/collector.yaml collector:/etc/otelcol-contrib/config.yaml
docker start collector
for revision in aaaa1111:0:8081 bbbb2222:20:8082; do
	hash=${revision%%:*}; rest=${revision#*:}; fail=${rest%%:*}; port=${rest#*:}
	docker run -d --rm --name "checkout-$hash" --network revgate-example -p "127.0.0.1:$port:8080" \
		-e OTEL_SERVICE_NAME=checkout \
		-e OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4318 \
		-e "OTEL_RESOURCE_ATTRIBUTES=k8s.namespace.name=demo,k8s.deployment.name=checkout,k8s.pod.label.pod-template-hash=$hash" \
		-e "FAIL_PERCENT=$fail" revgate-spring-example:dev
done
until curl -sf -o /dev/null http://127.0.0.1:8081/healthz && curl -sf -o /dev/null http://127.0.0.1:8082/healthz; do sleep 1; done
revgate send --url 'http://127.0.0.1:8081/checkout?i=5' --run-id spring-1 --count 100 --concurrency 4
revgate send --url 'http://127.0.0.1:8082/checkout?i=5' --run-id spring-1 --count 100 --concurrency 4
revgate compare --imbh-url http://127.0.0.1:4318 --namespace demo --deployment checkout --run-id spring-1 \
	--route 'GET /checkout' --baseline aaaa1111 --candidate bbbb2222 --expected-per-revision 100
docker stop checkout-aaaa1111 checkout-bbbb2222 collector imbhd
docker network rm revgate-example
```

The baseline fails no request and the candidate fails every request with `i=5`, so `compare` reports `regression` with exit code 1: 100 spans with no 5xx against 100 spans that are all 5xx. The agent exports a batch every 5 seconds, so `compare` waits a few seconds for the spans before it gives its verdict.

`revgate send` reports each response under `"revision": null`, because the app does not send the `x-revgate-revision` response header. Adding that header would be a change to the app. `compare` reads the revision of each span from its resource and does not need the header.

To read the spans from ClickHouse, replace the exporter of `collector.yaml` with the `clickhouse` exporter. The `transform` processor works the same way in front of it.
