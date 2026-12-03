use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::ContextualUserFragment;
use crate::context::MultiAgentRoleInstructions;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::ContentItemNamespace;

/// Configured or model-owned multi-agent instructions currently visible to the model.
#[derive(Clone, Debug)]
pub(crate) struct MultiAgentUsageHintState {
    instructions: MultiAgentRoleInstructions,
    pub(super) fingerprint: WorldStateHash,
    namespace: Option<ContentItemNamespace>,
}

impl MultiAgentUsageHintState {
    pub(crate) fn new(instructions: MultiAgentRoleInstructions) -> Self {
        let fingerprint = WorldStateHash::from_fragment(&instructions);
        Self {
            instructions,
            fingerprint,
            namespace: None,
        }
    }

    pub(crate) fn with_namespace(mut self, namespace: ContentItemNamespace) -> Self {
        self.namespace = Some(namespace);
        self
    }
}

impl WorldStateSection for MultiAgentUsageHintState {
    const ID: &'static str = "multi_agent_usage_hint";
    type Snapshot = WorldStateHash;

    fn matches_current_legacy_fragment(&self, role: &str, text: &str) -> bool {
        role == self.instructions.role()
            && text == self.instructions.render().into_text().unwrap_or_default()
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let fragment: Option<super::WorldStateFragment> = match previous {
            PreviousSectionState::Known(previous) if previous == &self.fingerprint => {
                return (None, Vec::new());
            }
            PreviousSectionState::Unknown => None,
            PreviousSectionState::Known(_) | PreviousSectionState::Absent => {
                Some(Box::new(self.instructions.clone().with_metadata(
                    ContentItemMetadata::tool(self.namespace.clone()),
                )))
            }
        };
        (
            Some(self.fingerprint.clone()),
            WorldStateUpdate::optional_standalone_boxed_fragment(fragment),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MultiAgentGuidanceState(pub(crate) usize);

impl MultiAgentGuidanceState {
    pub(crate) const KIND: &'static str = "multi_agent.guidance";
}

impl WorldStateSection for MultiAgentGuidanceState {
    const ID: &'static str = "multi_agent_guidance";
    type Snapshot = usize;

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        role == "developer" && text.starts_with("<multi_agent_guidance>")
    }

    fn has_retained_fragment_matcher() -> bool {
        true
    }

    fn matches_retained_fragment(role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let max_concurrency = self.0;
        if matches!(previous, PreviousSectionState::Known(previous) if *previous == max_concurrency)
        {
            return (None, Vec::new());
        }
        let text = if max_concurrency > 1 {
            format!(
                "<multi_agent_guidance>There are {max_concurrency} available concurrency slots, meaning that up to {max_concurrency} agents can be active at once, including you.</multi_agent_guidance>"
            )
        } else if matches!(
            previous,
            PreviousSectionState::Unknown | PreviousSectionState::Known(2..)
        ) {
            "<multi_agent_guidance>The previously provided multi-agent concurrency guidance no longer applies.</multi_agent_guidance>".to_owned()
        } else {
            return (None, Vec::new());
        };
        let fragment = codex_context_fragments::RenderedFragment::new(
            "developer",
            codex_context_fragments::AnnotatedContent::text(
                text,
                codex_protocol::models::ContentItemKind(Self::KIND.to_owned()),
                ContentItemMetadata::harness(),
            ),
        );
        (
            Some(max_concurrency),
            vec![WorldStateUpdate::item(fragment.into())],
        )
    }
}
