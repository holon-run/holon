use super::*;

pub fn collect_discovered_roots_from_registrations(
    _io: &'static dyn PackageIo,
    registrations: &[SkillRootRegistration],
) -> Result<Vec<SkillRootView>> {
    Ok(super::collect_discovered_roots_from_registrations(
        registrations,
    ))
}

pub fn retain_active_skills_for_catalog(
    _io: &'static dyn PackageIo,
    catalog: &[SkillCatalogEntry],
    active_skills: &[ActiveSkillRecord],
) -> Result<Vec<ActiveSkillRecord>> {
    Ok(super::retain_active_skills_for_catalog(
        catalog,
        active_skills,
    ))
}
