export { useAttempts, useResult, useRun, useRunRuntime, useSnapshots } from './queries'
export { strings } from './i18n'
export type { Lang } from './i18n'
export {
  agentPrompt,
  categoryLabel,
  hex,
  optional,
  place,
  problems,
  safeHttpUrl,
  safeText,
  verdictFromFindings,
} from './report'
export type { AnyCodeLinks } from './report'
export { default as AttemptsTable } from './ui/AttemptsTable.vue'
export { default as CandidateList } from './ui/CandidateList.vue'
export { default as CodeExcerpt } from './ui/CodeExcerpt.vue'
export { default as CodePlace } from './ui/CodePlace.vue'
export { default as CopyPrompt } from './ui/CopyPrompt.vue'
export { default as DeployContextSection } from './ui/DeployContextSection.vue'
export { default as DiffView } from './ui/DiffView.vue'
export { default as FindingArticle } from './ui/FindingArticle.vue'
export { default as FindingProvenanceBlocks } from './ui/FindingProvenanceBlocks.vue'
export { default as KeptCheckResultsSection } from './ui/KeptCheckResultsSection.vue'
export { default as ProseText } from './ui/ProseText.vue'
export { default as RequirementsSection } from './ui/RequirementsSection.vue'
export { default as ResultSummary } from './ui/ResultSummary.vue'
export { default as RevisionContinuityBanner } from './ui/RevisionContinuityBanner.vue'
export { default as RunChecks } from './ui/RunChecks.vue'
export { default as RunDisclosure } from './ui/RunDisclosure.vue'
export { default as RunFacts } from './ui/RunFacts.vue'
export { default as RunRuntimeSection } from './ui/RunRuntimeSection.vue'
export { default as RuntimeObservationsView } from './ui/RuntimeObservationsView.vue'
export { default as RunScope } from './ui/RunScope.vue'
export { default as RunVerdict } from './ui/RunVerdict.vue'
