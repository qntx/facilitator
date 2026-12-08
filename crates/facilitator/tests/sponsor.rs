//! Durable ATA sponsorship budget tests.

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::sync::Arc;
    use std::time::Duration;

    use facilitator::sponsor::SponsorStore;
    use r402::core::network::Network;
    use r402::core::time::{Clock, UnixTime};
    use r402::svm::sponsor::SponsorBudget;
    use r402_testkit::time::ManualClock;
    use solana_address::Address;

    fn fixture(
        _limit: u32,
        seconds: u64,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        Arc<ManualClock>,
        Network,
        Address,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sponsor.db");
        let clock = Arc::new(ManualClock::new(UnixTime::from_secs(seconds)));
        let network = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".parse().unwrap();
        (
            directory,
            path,
            clock,
            network,
            "11111111111111111111111111111111".parse().unwrap(),
        )
    }

    fn open(path: &std::path::Path, limit: u32, clock: Arc<ManualClock>) -> SponsorStore {
        let clock_trait: Arc<dyn Clock> = clock;
        SponsorStore::open(path, NonZeroU32::new(limit).unwrap(), clock_trait).unwrap()
    }

    #[tokio::test]
    async fn limit_payers_and_networks_are_enforced_independently() {
        let (_dir, path, clock, network, payer) = fixture(3, 86_400);
        let store = open(&path, 3, clock);
        for _ in 0..3 {
            assert!(store.charge(&network, &payer, 1).await.unwrap());
        }
        assert!(!store.charge(&network, &payer, 1).await.unwrap());
        assert!(!store.charge(&network, &payer, 2).await.unwrap());
        let other_payer = "4uQeVj5tqViQh7yWWGStvkEG1Zmhx6uasJtWCJziofM"
            .parse()
            .unwrap();
        assert!(store.charge(&network, &other_payer, 1).await.unwrap());
        let other_network: Network = "solana:11111111111111111111111111111111".parse().unwrap();
        assert!(store.charge(&other_network, &payer, 1).await.unwrap());
        assert!(!store.charge(&network, &payer, 4).await.unwrap());
    }

    #[tokio::test]
    async fn day_boundary_prunes_and_reopens_persist_counts() {
        let (_dir, path, clock, network, payer) = fixture(3, 86_399);
        {
            let store = open(&path, 3, Arc::clone(&clock));
            assert!(store.charge(&network, &payer, 3).await.unwrap());
            assert!(!store.charge(&network, &payer, 1).await.unwrap());
        }
        let reopened = open(&path, 3, Arc::clone(&clock));
        assert!(!reopened.charge(&network, &payer, 1).await.unwrap());
        clock.advance(Duration::from_secs(1));
        assert!(reopened.charge(&network, &payer, 1).await.unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM charges", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn concurrent_charges_grant_exactly_the_limit() {
        let (_dir, path, clock, network, payer) = fixture(10, 86_400);
        let store = Arc::new(open(&path, 10, clock));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..64 {
            let store = Arc::clone(&store);
            let network = network.clone();
            tasks.spawn(async move { store.charge(&network, &payer, 1).await.unwrap() });
        }
        let mut granted = 0;
        while let Some(result) = tasks.join_next().await {
            granted += usize::from(result.unwrap());
        }
        assert_eq!(granted, 10);
    }

    #[tokio::test]
    async fn refused_files_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        let foreign = directory.path().join("foreign.db");
        std::fs::write(&foreign, b"not sqlite").unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(UnixTime::from_secs(86_400)));
        assert!(SponsorStore::open(&foreign, NonZeroU32::MIN, Arc::clone(&clock)).is_err());

        let versioned = directory.path().join("versioned.db");
        let store = SponsorStore::open(&versioned, NonZeroU32::MIN, Arc::clone(&clock)).unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&versioned).unwrap();
        connection
            .execute("UPDATE meta SET value = 2 WHERE key = 'schema_version'", [])
            .unwrap();
        drop(connection);
        assert!(SponsorStore::open(&versioned, NonZeroU32::MIN, clock).is_err());
    }
}
