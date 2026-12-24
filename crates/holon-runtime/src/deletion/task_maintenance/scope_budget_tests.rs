use super::*;
#[tokio::test]
async fn deletion_task_rejects_bad_identity_and_state_without_size_quota() -> Result<()> {
    for table in ["agent_identities", "agent_states"] {
        let (_home, host) = crate::deletion::tests::metadata_test_host();
        let identity = crate::deletion::tests::metadata_identity(&host, "delete-scope-budget");
        let (_, mut job, _) = host.runtime_db().agent_deletions().begin(
            &identity.agent_id,
            identity.revision,
            "fixture",
            false,
        )?;
        job.status = AgentDeletionStatus::Running;
        job.phase = AgentDeletionPhase::Quiesce;
        host.runtime_db().agent_deletions().update(&job)?;
        let original: String = host.runtime_db().connection()?.query_row(
            &format!("SELECT payload_json FROM {table} WHERE agent_id=?1"),
            [&identity.agent_id],
            |r| r.get(0),
        )?;
        host.runtime_db().connection()?.execute(&format!("UPDATE {table} SET payload_json='{{'||hex(zeroblob(5*1024*1024)) WHERE agent_id=?1"),[&identity.agent_id])?;
        let result = host
            .terminalize_deletion_tasks(&identity.agent_id, &job, Utc::now())
            .await;
        if table == "agent_identities" {
            let error = result.err().context("bad scope identity accepted")?;
            assert!(format!("{error:#}").contains("deletion Task scope header is invalid"));
        } else {
            assert_eq!(
                result?, 0,
                "metadata-only empty Task inventory grants no State authority"
            );
        }
        let owner = host
            .bridge()
            .mutation_owner_for(&identity.agent_id, identity.incarnation)?;
        assert!(
            owner.capture().is_ok(),
            "no mutation ticket may begin before budget rejection"
        );
        host.runtime_db().connection()?.execute(
            &format!("UPDATE {table} SET payload_json=?1 WHERE agent_id=?2"),
            rusqlite::params![original, identity.agent_id],
        )?;
        assert_eq!(
            host.runtime_db()
                .agent_deletions()
                .latest_for_agent(&identity.agent_id)?
                .unwrap(),
            job
        );
        host.shutdown().await?;
    }
    Ok(())
}
