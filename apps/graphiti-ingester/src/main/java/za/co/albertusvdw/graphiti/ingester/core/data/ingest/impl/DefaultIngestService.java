package za.co.albertusvdw.graphiti.ingester.core.data.ingest.impl;

import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import lombok.extern.slf4j.Slf4j;
import org.springframework.stereotype.Service;
import za.co.albertusvdw.graphiti.ingester.application.config.GraphitiProperties;
import za.co.albertusvdw.graphiti.ingester.application.config.IngestProperties;
import za.co.albertusvdw.graphiti.ingester.core.common.exception.GraphitiException;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.Episode;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.EpisodeGrouper;
import za.co.albertusvdw.graphiti.ingester.core.data.export.ExportReader;
import za.co.albertusvdw.graphiti.ingester.core.data.graphiti.EpisodeSnapshot;
import za.co.albertusvdw.graphiti.ingester.core.data.graphiti.GraphitiClient;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestLedgerService;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestService;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestStatus;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestSummary;
import za.co.albertusvdw.graphiti.ingester.core.data.ingest.IngestedEpisode;

/**
 * Orchestrates one ingest run.
 *
 * <p><strong>Deliberately not {@code @Transactional}.</strong> This class spends minutes
 * inside HTTP calls to an extraction model that has been measured taking anywhere from 18s
 * to over 180s per episode. Wrapping that in a transaction — even a read-only one — would
 * pin a pooled database connection for the length of the whole batch. All persistence goes
 * through {@link IngestLedgerService}, whose transactions are short and database-only.
 */
@Slf4j
@Service
public class DefaultIngestService implements IngestService {

    /**
     * How many recent episodes to scan when verifying.
     *
     * <p>Wide enough that a just-posted episode is still inside the window after the other
     * episodes in the same batch have landed on top of it.
     */
    private static final int VERIFY_WINDOW = 100;

    /**
     * How many leading characters of the body must agree for two episodes to be treated as the
     * same one.
     *
     * <p>Episode names are window titles ("Email - [PERSON_x] - Outlook") and recur constantly
     * across genuinely distinct episodes, so name equality alone is not enough to confirm a
     * specific episode landed — see {@link EpisodeSnapshot}. Kept at
     * {@code minEpisodeBodyChars}'s default (40) so every episode that reaches this check has
     * enough body to compare, on both sides: ours because the thin-episode filter already
     * guarantees it, graphiti's because truncation in {@code get_episodes} responses, when it
     * happens, has only ever been observed well past this length.
     */
    private static final int CONTENT_MATCH_CHARS = 40;

    private final ExportReader exportReader;
    private final EpisodeGrouper episodeGrouper;
    private final GraphitiClient graphitiClient;
    private final IngestLedgerService ledger;
    private final IngestProperties ingestProperties;
    private final GraphitiProperties graphitiProperties;

    public DefaultIngestService(
            ExportReader exportReader,
            EpisodeGrouper episodeGrouper,
            GraphitiClient graphitiClient,
            IngestLedgerService ledger,
            IngestProperties ingestProperties,
            GraphitiProperties graphitiProperties) {
        this.exportReader = exportReader;
        this.episodeGrouper = episodeGrouper;
        this.graphitiClient = graphitiClient;
        this.ledger = ledger;
        this.ingestProperties = ingestProperties;
        this.graphitiProperties = graphitiProperties;
    }

    @Override
    public IngestSummary ingestAll() {
        List<Path> files = exportReader.listExportFiles();
        if (files.isEmpty()) {
            log.info("no export files to ingest");
            return IngestSummary.empty();
        }

        int grouped = 0;
        int skippedIngested = 0;
        int skippedThin = 0;
        List<Episode> pending = new ArrayList<>();

        for (Path file : files) {
            List<Episode> episodes = episodeGrouper.group(exportReader.read(file));
            grouped += episodes.size();

            Set<String> settled = ledger.findSettledKeys(keysOf(episodes));
            for (Episode episode : episodes) {
                if (settled.contains(episode.episodeKey())) {
                    skippedIngested++;
                } else if (episode.bodyLength() < ingestProperties.getMinEpisodeBodyChars()) {
                    skippedThin++;
                } else {
                    pending.add(episode);
                }
            }
        }

        Tally tally = pending.isEmpty() ? new Tally() : ingestPending(newBeforeRetries(pending));

        IngestSummary summary = new IngestSummary(
                files.size(),
                grouped,
                skippedIngested,
                skippedThin,
                tally.verified,
                tally.dropped,
                tally.failed,
                pending.size() - tally.attempted());
        log.info(
                "ingest run complete: {} file(s), {} episode(s) grouped, {} verified, {} dropped, {} failed,"
                        + " {} deferred, {} already ingested, {} too thin",
                summary.filesRead(),
                summary.episodesGrouped(),
                summary.verified(),
                summary.dropped(),
                summary.failed(),
                summary.deferred(),
                summary.skippedAlreadyIngested(),
                summary.skippedTooThin());
        return summary;
    }

    /**
     * Posts episodes one at a time until they are done, the per-run cap is reached, or a
     * dependency looks down. Whatever is left is picked up by the next run.
     */
    private Tally ingestPending(List<Episode> episodes) {
        Tally tally = new Tally();
        if (!graphitiClient.isHealthy()) {
            log.warn("graphiti is unavailable, leaving {} episode(s) for the next run", episodes.size());
            return tally;
        }

        List<Long> unconfirmed = new ArrayList<>();
        boolean extractionProven = false;
        int unconfirmedInARow = 0;

        for (Episode episode : episodes) {
            if (tally.attempted() >= ingestProperties.getMaxEpisodesPerRun()) {
                log.info("reached the cap of {} episode(s) per run", ingestProperties.getMaxEpisodesPerRun());
                break;
            }

            Result result = ingestOne(episode);
            if (result.outcome() == Outcome.GRAPH_DOWN) {
                log.warn("graphiti became unavailable, stopping this run");
                break;
            }
            switch (result.outcome()) {
                case CONFIRMED -> {
                    tally.verified++;
                    extractionProven = true;
                    unconfirmedInARow = 0;
                }
                // Says nothing about the model right now: it may have landed days ago.
                case LANDED_EARLIER -> tally.verified++;
                case UNCONFIRMED -> {
                    tally.dropped++;
                    unconfirmed.add(result.ledgerId());
                    unconfirmedInARow++;
                }
                default -> tally.failed++;
            }
            if (unconfirmedInARow >= graphitiProperties.getMaxConsecutiveUnconfirmed()) {
                log.warn(
                        "{} episodes in a row were accepted but never landed — the extraction model may be"
                                + " down, stopping this run",
                        unconfirmedInARow);
                break;
            }
        }

        // The graph cannot report that the model behind it is down, so an unconfirmed episode is
        // only held against its budget when something else did get through in the same run.
        if (!extractionProven) {
            unconfirmed.forEach(id -> ledger.releaseAttempt(id, "not confirmed, and nothing else landed either"));
        }
        return tally;
    }

    /**
     * Never-posted episodes first, otherwise keeping the chronological order. Retries at the
     * front could hit the consecutive-unconfirmed stop on every run and starve everything new.
     */
    private List<Episode> newBeforeRetries(List<Episode> pending) {
        Set<String> posted = ledger.findPostedKeys(keysOf(pending));
        List<Episode> ordered = new ArrayList<>(pending.size());
        pending.stream().filter(episode -> !posted.contains(episode.episodeKey())).forEach(ordered::add);
        pending.stream().filter(episode -> posted.contains(episode.episodeKey())).forEach(ordered::add);
        return ordered;
    }

    private List<String> keysOf(List<Episode> episodes) {
        return episodes.stream().map(Episode::episodeKey).toList();
    }

    private Result ingestOne(Episode episode) {
        String groupId = ingestProperties.groupIdFor(episode.domain());
        IngestedEpisode ledgerRow = ledger.claim(episode, groupId);
        Long ledgerId = ledgerRow.getId();

        // Already sent on an earlier run? Check whether it has since landed before sending it
        // again. Extraction routinely finishes after the verify budget expires, and re-posting
        // an episode that did land duplicates it in the graph — which is exactly what happened
        // before this check existed: the same content appeared under several names, one copy
        // per run, and no amount of retrying would ever converge.
        if (ledgerRow.getPostedAt() != null && graphitiProperties.isVerifyAfterPost()) {
            Confirmation earlier = checkGraph(episode, groupId);
            if (earlier == Confirmation.UNKNOWN && !graphitiClient.isHealthy()) {
                ledger.releaseAttempt(ledgerId, "graph unavailable while looking for an earlier post");
                return new Result(Outcome.GRAPH_DOWN, ledgerId);
            }
            if (earlier == Confirmation.LANDED) {
                log.info("episode '{}' had landed after all — marking verified, not re-posting", episode.name());
                ledger.markVerified(ledgerId);
                return new Result(Outcome.LANDED_EARLIER, ledgerId);
            }
        }

        int attemptBudget = attemptBudgetFor(groupId);
        if (ledgerRow.getAttempts() > attemptBudget) {
            log.warn("episode '{}' exhausted its {} attempt(s), parking as failed", episode.name(), attemptBudget);
            ledger.markFailed(ledgerId, IngestStatus.FAILED, "attempt budget exhausted");
            return new Result(Outcome.FAILED, ledgerId);
        }

        try {
            postWithBackoff(episode, groupId);
        } catch (RuntimeException exception) {
            // Deliberately catches RuntimeException, not just GraphitiException. One episode
            // must never be able to abort the batch — #17 asks for resume-from-cursor
            // behaviour, and an unwrapped transport exception escaping here would take every
            // remaining episode down with it.
            if (Thread.currentThread().isInterrupted()) {
                throw exception;
            }
            log.warn("episode '{}' failed to post: {}", episode.name(), exception.getMessage());
            boolean retryable = exception instanceof GraphitiException failure && failure.isRetryable();
            if (retryable && !graphitiClient.isHealthy()) {
                ledger.releaseAttempt(ledgerId, exception.getMessage());
                return new Result(Outcome.GRAPH_DOWN, ledgerId);
            }
            // With the graph up, a retryable failure costs one attempt and stays PENDING for a
            // later run. FAILED is terminal, so it is only for what cannot succeed by retrying.
            ledger.markFailed(
                    ledgerId, retryable ? IngestStatus.PENDING : IngestStatus.FAILED, exception.getMessage());
            return new Result(Outcome.FAILED, ledgerId);
        }
        ledger.markPosted(ledgerId);

        if (!graphitiProperties.isVerifyAfterPost()) {
            return new Result(Outcome.CONFIRMED, ledgerId);
        }
        Confirmation confirmation = confirmLanded(episode, groupId);
        if (confirmation == Confirmation.LANDED) {
            ledger.markVerified(ledgerId);
            return new Result(Outcome.CONFIRMED, ledgerId);
        }
        if (confirmation == Confirmation.UNKNOWN && !graphitiClient.isHealthy()) {
            // Stays POSTED: the next run looks for it before posting again.
            ledger.releaseAttempt(ledgerId, "graph unavailable while confirming");
            return new Result(Outcome.GRAPH_DOWN, ledgerId);
        }

        // Deliberately does not assert a silent drop. Absence at this point means only that it
        // had not appeared within the budget — it may still be extracting. The next run checks
        // before re-posting, so a late arrival is picked up rather than duplicated.
        long budgetSeconds =
                graphitiProperties.getVerifyDelay().toSeconds() * graphitiProperties.getVerifyAttempts();
        log.warn(
                "episode '{}' not confirmed within {}s — still extracting, or silently dropped (fork issue #20)."
                        + " The next run re-checks before re-posting.",
                episode.name(),
                budgetSeconds);
        ledger.markFailed(ledgerId, IngestStatus.DROPPED, "not confirmed within " + budgetSeconds + "s");
        return new Result(Outcome.UNCONFIRMED, ledgerId);
    }

    /**
     * How many claims an episode gets before it is parked as failed. Separate from the retries
     * inside {@link #postWithBackoff}, which cover transient transport errors within one claim;
     * this budget counts whole post-and-confirm rounds across runs. See
     * {@link IngestProperties#getUnclassifiedMaxAttempts()} for why unclassified gets fewer.
     */
    private int attemptBudgetFor(String groupId) {
        return groupId.equals(ingestProperties.getUnclassifiedGroupId())
                ? ingestProperties.getUnclassifiedMaxAttempts()
                : graphitiProperties.getMaxAttempts();
    }

    /** Posts, retrying only on failures that could plausibly succeed next time. */
    private void postWithBackoff(Episode episode, String groupId) {
        Duration backoff = graphitiProperties.getInitialBackoff();
        GraphitiException last = null;

        for (int attempt = 1; attempt <= graphitiProperties.getMaxAttempts(); attempt++) {
            try {
                graphitiClient.addMemory(episode, groupId);
                return;
            } catch (GraphitiException exception) {
                last = exception;
                if (!exception.isRetryable() || attempt == graphitiProperties.getMaxAttempts()) {
                    throw exception;
                }
                log.debug(
                        "post attempt {}/{} for '{}' failed ({}), retrying in {}s",
                        attempt,
                        graphitiProperties.getMaxAttempts(),
                        episode.name(),
                        exception.getMessage(),
                        backoff.toSeconds());
                sleep(backoff);
                backoff = nextBackoff(backoff);
            }
        }
        throw last;
    }

    /** Single immediate presence check, with no waiting. {@code UNKNOWN} if it could not be made. */
    private Confirmation checkGraph(Episode episode, String groupId) {
        try {
            return landed(episode, graphitiClient.recentEpisodes(groupId, VERIFY_WINDOW))
                    ? Confirmation.LANDED
                    : Confirmation.ABSENT;
        } catch (GraphitiException exception) {
            // A failed check is not evidence of a drop — the episode may well have landed.
            log.debug("presence check failed: {}", exception.getMessage());
            return Confirmation.UNKNOWN;
        }
    }

    /**
     * Checks that a posted episode actually exists.
     *
     * <p>{@code add_memory} returns once the episode is queued, so absence immediately after
     * posting means nothing. Each check is spaced by {@code verifyDelay} to give the queue
     * time to work through it before concluding it was dropped.
     *
     * @return {@code UNKNOWN} when the last check could not be made at all
     */
    private Confirmation confirmLanded(Episode episode, String groupId) {
        Confirmation latest = Confirmation.UNKNOWN;
        for (int attempt = 1; attempt <= graphitiProperties.getVerifyAttempts(); attempt++) {
            sleep(graphitiProperties.getVerifyDelay());
            latest = checkGraph(episode, groupId);
            if (latest == Confirmation.LANDED) {
                return latest;
            }
        }
        return latest;
    }

    /**
     * True when a snapshot in {@code candidates} is this specific episode, not merely one that
     * shares its window-title name. See {@link EpisodeSnapshot} for why name alone is unsound.
     */
    private boolean landed(Episode episode, List<EpisodeSnapshot> candidates) {
        String expected = contentPrefix(episode.body());
        return candidates.stream()
                .anyMatch(candidate ->
                        episode.name().equals(candidate.name()) && contentPrefix(candidate.content()).equals(expected));
    }

    private String contentPrefix(String value) {
        if (value == null) {
            return "";
        }
        String stripped = value.strip();
        return stripped.substring(0, Math.min(CONTENT_MATCH_CHARS, stripped.length()));
    }

    private Duration nextBackoff(Duration current) {
        Duration doubled = current.multipliedBy(2);
        return doubled.compareTo(graphitiProperties.getMaxBackoff()) > 0
                ? graphitiProperties.getMaxBackoff()
                : doubled;
    }

    private void sleep(Duration duration) {
        try {
            Thread.sleep(duration.toMillis());
        } catch (InterruptedException exception) {
            Thread.currentThread().interrupt();
            throw new GraphitiException("ingest run interrupted while waiting", exception, false);
        }
    }

    private enum Confirmation {
        LANDED,
        ABSENT,
        UNKNOWN
    }

    private enum Outcome {
        CONFIRMED,
        LANDED_EARLIER,
        UNCONFIRMED,
        FAILED,
        GRAPH_DOWN
    }

    private record Result(Outcome outcome, Long ledgerId) {}

    private static class Tally {

        private int verified;
        private int dropped;
        private int failed;

        private int attempted() {
            return verified + dropped + failed;
        }
    }
}
