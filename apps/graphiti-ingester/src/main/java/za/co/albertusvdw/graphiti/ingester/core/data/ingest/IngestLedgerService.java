package za.co.albertusvdw.graphiti.ingester.core.data.ingest;

import java.util.List;
import java.util.Set;
import za.co.albertusvdw.graphiti.ingester.core.data.episode.Episode;

/**
 * Owns every read and write of the ingest ledger.
 *
 * <p>Split out from the ingest orchestrator so that database transactions stay short and
 * database-only. The orchestrator spends minutes at a time inside HTTP calls to the
 * extraction model, and a transaction held open across that would pin a pooled connection
 * for the duration of the whole batch.
 */
public interface IngestLedgerService {

    /** Episode keys already in a terminal state, which a re-run must not touch. */
    Set<String> findSettledKeys(List<String> episodeKeys);

    /** Insert or fetch the ledger row for an episode, and count this attempt against it. */
    IngestedEpisode claim(Episode episode, String groupId);

    /** Of these keys, the ones already posted at least once. */
    Set<String> findPostedKeys(List<String> episodeKeys);

    /**
     * Gives back the attempt counted by {@link #claim}, for when a dependency was down and the
     * episode never had a fair try. The status is left as it is.
     */
    void releaseAttempt(Long id, String reason);

    void markPosted(Long id);

    void markVerified(Long id);

    void markFailed(Long id, IngestStatus terminalStatus, String error);

    /**
     * Gives every currently-FAILED row a fresh attempt budget, so the next scheduled run
     * retries them instead of leaving them abandoned. See {@link IngestStatus#isTerminal()}
     * for why FAILED needs an explicit way back rather than retrying itself on a schedule.
     *
     * @return how many rows were reset
     */
    int retryFailed();

    IngestReport report();
}
