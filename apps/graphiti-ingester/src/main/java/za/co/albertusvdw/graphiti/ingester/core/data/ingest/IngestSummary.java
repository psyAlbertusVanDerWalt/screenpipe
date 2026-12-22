package za.co.albertusvdw.graphiti.ingester.core.data.ingest;

/**
 * What one ingest run did.
 *
 * <p>{@code deferred} counts episodes left for a later run because this one stopped early: the
 * graph was down, extraction looked down, or the per-run cap was reached.
 */
public record IngestSummary(
        int filesRead,
        int episodesGrouped,
        int skippedAlreadyIngested,
        int skippedTooThin,
        int verified,
        int dropped,
        int failed,
        int deferred) {

    public static IngestSummary empty() {
        return new IngestSummary(0, 0, 0, 0, 0, 0, 0, 0);
    }

    public int attempted() {
        return verified + dropped + failed;
    }
}
