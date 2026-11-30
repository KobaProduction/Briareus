//! Application contract for idempotent node-role provisioning.
use std::future::Future;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RoleRegistration {
    Existing,
    Created,
}

#[derive(Debug)]
pub(crate) struct ProvisioningError;

impl std::fmt::Display for ProvisioningError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Node role provisioning failed")
    }
}
impl std::error::Error for ProvisioningError {}

pub(crate) trait NodeRoleProvisioner {
    fn ensure_role(
        &self,
        role: &NodeRole,
    ) -> impl Future<Output = Result<RoleRegistration, ProvisioningError>> + Send;
}

pub(crate) struct NodeRole {
    project: String,
    key: String,
}

impl NodeRole {
    pub(crate) fn new(project: &str, key: &str) -> Result<Self, ProvisioningError> {
        let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
        if key.is_empty()
            || key.len() > 63
            || !key.as_bytes().first().is_some_and(|c| alnum(*c))
            || !key.as_bytes().last().is_some_and(|c| alnum(*c))
            || !key.bytes().all(|c| alnum(c) || c == b'-')
            || project.is_empty()
            || project.len() > 200
            || !project
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
        {
            return Err(ProvisioningError);
        }
        Ok(Self {
            project: project.to_owned(),
            key: key.to_owned(),
        })
    }

    pub(crate) fn project(&self) -> &str {
        &self.project
    }
    pub(crate) fn key(&self) -> &str {
        &self.key
    }
}

pub(crate) async fn ensure_node_role(
    provisioner: &impl NodeRoleProvisioner,
    role: &NodeRole,
) -> Result<RoleRegistration, ProvisioningError> {
    provisioner.ensure_role(role).await
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Provisioner;
    impl NodeRoleProvisioner for Provisioner {
        async fn ensure_role(
            &self,
            role: &NodeRole,
        ) -> Result<RoleRegistration, ProvisioningError> {
            assert_eq!(role.project(), "project");
            assert_eq!(role.key(), "tambov");
            Ok(RoleRegistration::Existing)
        }
    }

    #[tokio::test]
    async fn provisioning_is_provider_independent() {
        let role = NodeRole::new("project", "tambov").unwrap();
        assert_eq!(
            ensure_node_role(&Provisioner, &role).await.unwrap(),
            RoleRegistration::Existing
        );
        for key in ["", "-node", "node-", "Node", "node/other"] {
            assert!(NodeRole::new("project", key).is_err());
        }
        assert!(NodeRole::new("project/other", "node").is_err());
    }
}
