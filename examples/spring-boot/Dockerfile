FROM gradle:9.2.1-jdk25-noble AS build
WORKDIR /src
RUN curl --fail --silent --show-error --location --retry 5 --retry-all-errors --retry-delay 5 --output opentelemetry-javaagent.jar \
		https://repo1.maven.org/maven2/io/opentelemetry/javaagent/opentelemetry-javaagent/2.34.0/opentelemetry-javaagent-2.34.0.jar && \
	echo 'da44154cea128257779c8a782b9651fd7c0c6aa177cd3810f9a867ac8509555d  opentelemetry-javaagent.jar' | sha256sum --check --strict
COPY settings.gradle.kts build.gradle.kts ./
COPY src ./src
RUN gradle --no-daemon --quiet bootJar

FROM eclipse-temurin:25.0.5.1_2-jre-noble
COPY --from=build /src/opentelemetry-javaagent.jar /opt/opentelemetry-javaagent.jar
COPY --from=build /src/build/libs/checkout.jar /opt/checkout.jar
ENV JAVA_TOOL_OPTIONS=-javaagent:/opt/opentelemetry-javaagent.jar \
	OTEL_INSTRUMENTATION_HTTP_SERVER_CAPTURE_REQUEST_HEADERS=x-revgate-run-id \
	OTEL_METRICS_EXPORTER=none \
	OTEL_LOGS_EXPORTER=none
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["java", "-jar", "/opt/checkout.jar"]
