package za.co.albertusvdw.graphiti.ingester.core.data.graphiti.impl;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;
import static org.springframework.test.web.client.ExpectedCount.manyTimes;
import static org.springframework.test.web.client.match.MockRestRequestMatchers.anything;
import static org.springframework.test.web.client.response.MockRestResponseCreators.withSuccess;

import com.fasterxml.jackson.databind.ObjectMapper;
import java.time.Instant;
import java.util.List;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.springframework.http.HttpHeaders;
import org.springframework.http.MediaType;
import org.springframework.test.web.client.MockRestServiceServer;
import org.springframework.web.client.RestClient;
import za.co.albertusvdw.graphiti.ingester.application.config.GraphitiProperties;
import za.co.albertusvdw.graphiti.ingester.core.common.exception.GraphitiException;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.ActivityDomain;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.Episode;
import za.co.albertusvdw.graphiti.ingester.core.data.export.SemanticKind;

/**
 * graphiti-mcp catches its own exceptions and returns them as ordinary results
 * ({@code {"error": "..."}} or {@code {"status": "error"}}), without MCP's {@code isError}.
 */
class McpGraphitiClientToolErrorTest {

    private static final Episode EPISODE = new Episode(
            "key",
            "name",
            "body",
            SemanticKind.DOCUMENT,
            ActivityDomain.WORK,
            Instant.parse("2026-08-07T09:00:00Z"),
            List.of(1L));

    @Test
    @DisplayName("a server that cannot reach its database is not healthy")
    void databaseDownIsUnhealthy() {
        assertThat(clientAnswering("{\"structuredContent\":{\"status\":\"error\",\"message\":\"db down\"}}")
                        .isHealthy())
                .isFalse();
    }

    @Test
    @DisplayName("the status is also read from the result wrapper and from text content")
    void databaseDownIsUnhealthyInEveryEnvelope() {
        assertThat(clientAnswering("{\"structuredContent\":{\"result\":{\"status\":\"error\",\"message\":\"x\"}}}")
                        .isHealthy())
                .isFalse();
        assertThat(clientAnswering(
                                "{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"status\\\":\\\"error\\\"}\"}]}")
                        .isHealthy())
                .isFalse();
    }

    @Test
    void okStatusIsHealthy() {
        assertThat(clientAnswering("{\"structuredContent\":{\"status\":\"ok\",\"message\":\"fine\"}}")
                        .isHealthy())
                .isTrue();
    }

    @Test
    @DisplayName("add_memory answering with an error payload is a failed post, not a queued episode")
    void addMemoryErrorPayloadThrows() {
        McpGraphitiClient client =
                clientAnswering("{\"structuredContent\":{\"result\":{\"error\":\"Services not initialized\"}}}");

        assertThatThrownBy(() -> client.addMemory(EPISODE, "group"))
                .isInstanceOf(GraphitiException.class)
                .hasMessageContaining("Services not initialized");
    }

    @Test
    void addMemorySuccessPayloadDoesNotThrow() {
        clientAnswering("{\"structuredContent\":{\"result\":{\"message\":\"queued\"}}}").addMemory(EPISODE, "group");
    }

    @Test
    @DisplayName("a failed episode lookup throws instead of reading as 'episode absent'")
    void recentEpisodesErrorPayloadThrows() {
        McpGraphitiClient client =
                clientAnswering("{\"structuredContent\":{\"result\":{\"error\":\"Error getting episodes\"}}}");

        assertThatThrownBy(() -> client.recentEpisodes("group", 10)).isInstanceOf(GraphitiException.class);
    }

    /** A client whose every call, handshake included, is answered with {@code toolResult}. */
    private McpGraphitiClient clientAnswering(String toolResult) {
        GraphitiProperties properties = new GraphitiProperties();
        RestClient.Builder builder = RestClient.builder();
        HttpHeaders session = new HttpHeaders();
        session.add("Mcp-Session-Id", "session");
        MockRestServiceServer.bindTo(builder)
                .build()
                .expect(manyTimes(), anything())
                .andRespond(withSuccess(
                                "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":" + toolResult + "}",
                                MediaType.APPLICATION_JSON)
                        .headers(session));
        return new McpGraphitiClient(builder, new ObjectMapper(), properties);
    }
}
