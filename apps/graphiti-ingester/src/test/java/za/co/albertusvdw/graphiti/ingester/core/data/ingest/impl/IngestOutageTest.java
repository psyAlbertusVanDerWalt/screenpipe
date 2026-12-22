package za.co.albertusvdw.graphiti.ingester.core.data.ingest.impl;

import static org.assertj.core.api.Assertions.assertThat;
import static org.mockito.ArgumentMatchers.any;
import static org.mockito.Mockito.mock;
import static org.mockito.Mockito.when;

import java.nio.file.Path;
import java.time.Duration;
import java.time.Instant;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.stream.IntStream;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.autoconfigure.orm.jpa.DataJpaTest;
import org.springframework.context.annotation.Import;
import org.springframework.transaction.annotation.Propagation;
import org.springframework.transaction.annotation.Transactional;
import za.co.albertusvdw.graphiti.ingester.application.config.GraphitiProperties;
import za.co.albertusvdw.graphiti.ingester.application.config.IngestProperties;
import za.co.albertusvdw.graphiti.ingester.core.common.exception.GraphitiException;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.ActivityDomain;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.Episode;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.EpisodeGrouper;
import za.co.albertusvdw.graphiti.ingester.core.data.export.ExportReader;
import za.co.albertusvdw.graphiti.ingester.core.data.export.SemanticKind;
import za.co.albertusvdw.graphiti.ingester.core.data.graphiti.EpisodeSnapshot;
import za.co.albertusvdw.graphiti.ingester.core.data.graphiti.GraphitiClient;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestLedgerService;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestStatus;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestSummary;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestedEpisode;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestedEpisodeRepository;

/**
 * Repeated runs through an outage, against the real ledger. Attempt budgets are only
 * meaningful across runs, so the ledger is not mocked here.
 */
@DataJpaTest
@Import(DefaultIngestLedgerService.class)
@Transactional(propagation = Propagation.NOT_SUPPORTED)
class IngestOutageTest {

    @Autowired
    private IngestedEpisodeRepository repository;

    @Autowired
    private IngestLedgerService ledger;

    private final FakeGraphiti graphiti = new FakeGraphiti();
    private final EpisodeGrouper grouper = mock(EpisodeGrouper.class);
    private final IngestProperties ingestProperties = new IngestProperties();
    private final GraphitiProperties graphitiProperties = new GraphitiProperties();
    private DefaultIngestService service;

    @BeforeEach
    void setUp() {
        repository.deleteAll();
        graphitiProperties.setInitialBackoff(Duration.ZERO);
        graphitiProperties.setVerifyDelay(Duration.ZERO);
        graphitiProperties.setVerifyAttempts(2);
        ExportReader reader = mock(ExportReader.class);
        when(reader.listExportFiles()).thenReturn(List.of(Path.of("2026-12-06.jsonl")));
        when(reader.read(any())).thenReturn(List.of());
        service = new DefaultIngestService(
                reader, grouper, graphiti, ledger, ingestProperties, graphitiProperties);
    }

    @Test
    @DisplayName("graph down for weeks: nothing is parked, and everything lands once it is back")
    void graphOutageCostsNoAttempts() {
        export(3);
        graphiti.graphUp = false;

        for (int run = 0; run < 24; run++) {
            IngestSummary summary = service.ingestAll();
            assertThat(summary.failed()).isZero();
            assertThat(summary.deferred()).isEqualTo(3);
        }

        graphiti.graphUp = true;
        assertThat(service.ingestAll().verified()).isEqualTo(3);
    }

    @Test
    @DisplayName("graph dying between the health check and the post stops the run without charging it")
    void graphDyingBeforeThePostIsNotCharged() {
        export(3);
        graphiti.dieOnPost = true;

        IngestSummary summary = service.ingestAll();

        assertThat(summary.failed()).isZero();
        assertThat(summary.deferred()).isEqualTo(3);
        assertThat(repository.findAll()).singleElement().satisfies(row -> {
            assertThat(row.getAttempts()).isZero();
            assertThat(row.getStatus()).isEqualTo(IngestStatus.PENDING);
        });
    }

    @Test
    @DisplayName("graph dying while a post is being confirmed leaves it posted, not dropped")
    void graphDyingDuringConfirmationIsNotADrop() {
        export(2);
        graphiti.dieAfterPost = true;

        IngestSummary summary = service.ingestAll();

        assertThat(summary.dropped()).isZero();
        assertThat(summary.deferred()).isEqualTo(2);
        assertThat(repository.findAll()).singleElement().satisfies(row -> {
            assertThat(row.getAttempts()).isZero();
            assertThat(row.getStatus()).isEqualTo(IngestStatus.POSTED);
        });

        // It had landed: the next run must find it rather than post it twice.
        graphiti.dieAfterPost = false;
        graphiti.graphUp = true;
        assertThat(service.ingestAll().verified()).isEqualTo(2);
        assertThat(graphiti.posts).hasSize(2).doesNotHaveDuplicates();
    }

    @Test
    @DisplayName("graph dying during the already-landed check does not park an episode on its last claim")
    void graphDyingDuringPresenceCheckIsNotCharged() {
        export(1);
        Episode episode = episodes(0, 1).get(0);
        Long id = null;
        for (int i = 0; i < graphitiProperties.getMaxAttempts(); i++) {
            id = ledger.claim(episode, ingestProperties.getWorkGroupId()).getId();
        }
        ledger.markPosted(id);
        graphiti.dieOnLookup = true;

        IngestSummary summary = service.ingestAll();

        assertThat(summary.deferred()).isEqualTo(1);
        assertThat(repository.findAll()).singleElement().satisfies(row -> {
            assertThat(row.getAttempts()).isEqualTo(graphitiProperties.getMaxAttempts());
            assertThat(row.getStatus()).isEqualTo(IngestStatus.POSTED);
        });
    }

    @Test
    @DisplayName("model down for weeks: each run stops early, nothing is parked, and all of it lands later")
    void modelOutageCostsNoAttempts() {
        export(12);
        graphiti.modelUp = false;

        for (int run = 0; run < 24; run++) {
            int before = graphiti.posts.size();
            IngestSummary summary = service.ingestAll();
            assertThat(summary.failed()).isZero();
            assertThat(graphiti.posts.size() - before)
                    .isEqualTo(graphitiProperties.getMaxConsecutiveUnconfirmed());
        }
        assertThat(ledger.report().failed()).isZero();

        graphiti.modelUp = true;
        assertThat(service.ingestAll().verified()).isEqualTo(12);
    }

    @Test
    @DisplayName("episodes the model cannot handle are still charged, and never block new ones")
    void badEpisodesStillExhaustTheirBudget() {
        // More bad episodes than the stop threshold, all older than the good ones.
        List<Episode> episodes = new ArrayList<>(episodes(0, 6));
        episodes.forEach(episode -> graphiti.unextractable.add(episode.name()));
        episodes.addAll(episodes(6, 1));
        when(grouper.group(any())).thenReturn(episodes);

        for (int run = 1; run <= 12; run++) {
            service.ingestAll();
            // A normal day keeps adding something the model can extract.
            episodes.addAll(episodes(6 + run, 1));
        }

        assertThat(ledger.report().failed()).isEqualTo(6);
        assertThat(ledger.report().verified()).isEqualTo(12);
    }

    @Test
    @DisplayName("one episode the healthy server refuses is retried on later runs until its budget is gone")
    void refusedEpisodeIsChargedButNotParkedImmediately() {
        export(2);
        graphiti.refused.add("episode 0");

        IngestSummary first = service.ingestAll();

        assertThat(first.failed()).isEqualTo(1);
        assertThat(first.verified()).isEqualTo(1);
        assertThat(ledger.report().failed()).isZero();

        for (int run = 0; run < graphitiProperties.getMaxAttempts(); run++) {
            service.ingestAll();
        }
        assertThat(ledger.report().failed()).isEqualTo(1);
    }

    @Test
    @DisplayName("a backlog is spread over runs instead of being posted in one")
    void backlogIsCappedPerRun() {
        export(5);
        ingestProperties.setMaxEpisodesPerRun(2);

        assertThat(service.ingestAll()).satisfies(summary -> {
            assertThat(summary.verified()).isEqualTo(2);
            assertThat(summary.deferred()).isEqualTo(3);
        });
        assertThat(graphiti.posts).containsExactly("episode 0", "episode 1");
        assertThat(service.ingestAll().verified()).isEqualTo(2);
        assertThat(service.ingestAll().verified()).isEqualTo(1);
        assertThat(repository.findAll()).extracting(IngestedEpisode::getStatus).containsOnly(IngestStatus.VERIFIED);
    }

    private void export(int count) {
        when(grouper.group(any())).thenReturn(episodes(0, count));
    }

    @Test
    @DisplayName("an episode that landed is confirmed however many older ones the group holds")
    void confirmsInALargeGroup() {
        IntStream.range(0, 500).forEach(i -> graphiti.graph.add(new EpisodeSnapshot("old " + i, "old body " + i)));
        when(grouper.group(any())).thenReturn(episodes(0, 1));

        assertThat(service.ingestAll().verified()).isEqualTo(1);
        service.ingestAll();

        assertThat(graphiti.posts).hasSize(1);
    }

    @Test
    @DisplayName("a different episode with the same title and opening is not taken for this one")
    void doesNotConfirmALookalike() {
        String opening = "Conversation in the same window, with the same participants as before. ";
        Episode wanted = new Episode(
                "key-new", "Same title", opening + "Today's content.", SemanticKind.CONVERSATION,
                ActivityDomain.WORK, Instant.parse("2026-12-06T08:00:00Z"), List.of(1L));
        graphiti.graph.add(new EpisodeSnapshot("Same title", opening + "Yesterday's content."));
        graphiti.modelUp = false;
        when(grouper.group(any())).thenReturn(List.of(wanted));

        assertThat(service.ingestAll().verified()).isZero();
    }

    private List<Episode> episodes(int from, int count) {
        return IntStream.range(from, from + count)
                .mapToObj(i -> new Episode(
                        "key-" + i,
                        "episode " + i,
                        "body of episode " + i + " " + "x".repeat(100),
                        SemanticKind.CONVERSATION,
                        ActivityDomain.WORK,
                        Instant.parse("2026-12-06T08:00:00Z").plusSeconds(i),
                        List.of((long) i)))
                .toList();
    }

    /** Behaves like graphiti-mcp: accepts posts whether or not the model can process them. */
    private static class FakeGraphiti implements GraphitiClient {

        boolean graphUp = true;
        boolean modelUp = true;
        boolean dieOnPost;
        boolean dieAfterPost;
        boolean dieOnLookup;
        final Set<String> unextractable = new HashSet<>();
        final Set<String> refused = new HashSet<>();
        final List<String> posts = new ArrayList<>();
        private final List<EpisodeSnapshot> graph = new ArrayList<>();

        @Override
        public void addMemory(Episode episode, String groupId) {
            if (dieOnPost) {
                graphUp = false;
            }
            requireGraph();
            if (refused.contains(episode.name())) {
                throw new GraphitiException("refused", true);
            }
            posts.add(episode.name());
            if (modelUp && !unextractable.contains(episode.name())) {
                graph.add(new EpisodeSnapshot(episode.name(), episode.body()));
            }
            if (dieAfterPost) {
                graphUp = false;
            }
        }

        @Override
        public List<EpisodeSnapshot> recentEpisodes(String groupId, int maxEpisodes) {
            if (dieOnLookup) {
                graphUp = false;
            }
            requireGraph();
            // Like get_episodes: the limit applies in uuid order, so it keeps an arbitrary
            // subset, not the newest. Oldest-first is the worst case for a new episode.
            return graph.stream().limit(maxEpisodes).toList();
        }

        @Override
        public boolean isHealthy() {
            return graphUp;
        }

        private void requireGraph() {
            if (!graphUp) {
                throw new GraphitiException("connection refused", true);
            }
        }
    }
}
