import type { Schemas } from '@/modules/Api'

export type Lang = Schemas['ReviewLanguage']

export interface ReportStrings {
  reportTitle: string
  revision: string
  target: string
  diffBase: string
  head: string
  branch: string
  stagedHead: string
  worktreeHead: string
  openPullRequest: string
  closedPullRequest: string
  mergedPullRequest: string
  openMergeRequest: string
  closedMergeRequest: string
  mergedMergeRequest: string
  forkHead: string
  snapshotExpired: string
  costKnown: string
  unknownCostCalls: string
  reusedCalls: string
  notSpent: string
  modelCalls: string
  tokensInOut: string
  engine: string
  limitReached: string
  fixFirst: string
  findingsByFile: string
  noFileAnchor: string
  noFindings: string
  noFilteredFindings: string
  filters: string
  filterSeverity: string
  filterCategory: string
  filterFilePlaceholder: string
  allSeverities: string
  allCategories: string
  clearFilters: string
  copyPromptAll: string
  copyPromptOne: string
  copyPatchAll: string
  copyPatchOne: string
  copied: string
  copyRefused: string
  sourceUnavailable: string
  openOnGithub: string
  openOnGitlab: string
  changeDiff: string
  suggestedFix: string
  deleteLines: string
  when: string
  consequence: string
  alsoOnLines: string
  suggested: string
  remediation: string
  toCheck: string
  limitation: string
  noEofNewline: string
  gapsHeading: string
  noGaps: string
  unknownObligations: string
  requiredTag: string
  unreviewedPaths: string
  hiddenInChange: string
  hiddenInChangeNote: string
  openQuestions: string
  unresolvedCandidates: string
  architectureHeading: string
  baseChecked: string
  baseNotChecked: string
  fixedInHead: string
  policyHeading: string
  policySource: string
  policyProposed: string
  obligationsHeading: string
  evidenceHeading: string
  scopeHeading: string
  advisoryNote: string
  sideOld: string
  sideNew: string
  expandLines: (count: number) => string
  collapseLines: string
}

const EN: ReportStrings = {
  reportTitle: 'Sych review',
  revision: 'revision',
  target: 'Target',
  diffBase: 'Diff base',
  head: 'Head',
  branch: 'Branch',
  stagedHead: 'staged index (uncommitted)',
  worktreeHead: 'working tree (uncommitted)',
  openPullRequest: 'open pull request',
  closedPullRequest: 'closed pull request',
  mergedPullRequest: 'merged pull request',
  openMergeRequest: 'open merge request',
  closedMergeRequest: 'closed merge request',
  mergedMergeRequest: 'merged merge request',
  forkHead: 'fork head',
  snapshotExpired: 'Source snapshot expired; findings remain from the saved result.',
  costKnown: 'known',
  unknownCostCalls: 'of unknown cost',
  reusedCalls: 'reused from an earlier run',
  notSpent: 'not spent again',
  modelCalls: 'Model calls',
  tokensInOut: 'Tokens in / out',
  engine: 'Engine',
  limitReached: 'A budget or size limit stopped part of the review before it finished.',
  fixFirst: 'Fix first',
  findingsByFile: 'Findings by file',
  noFileAnchor: 'Repository-wide',
  noFindings: 'No findings recorded in this run.',
  noFilteredFindings: 'No findings match the current filters.',
  filters: 'Filters',
  filterSeverity: 'Severity',
  filterCategory: 'Category',
  filterFilePlaceholder: 'Filter by file path...',
  allSeverities: 'All severities',
  allCategories: 'All categories',
  clearFilters: 'Clear filters',
  copyPromptAll: 'Copy agent prompt',
  copyPromptOne: 'Copy agent prompt',
  copyPatchAll: 'Copy patch',
  copyPatchOne: 'Copy patch',
  copied: 'Copied',
  copyRefused: 'Could not copy; select the text below by hand',
  sourceUnavailable: 'Source unavailable',
  openOnGithub: 'View on GitHub',
  openOnGitlab: 'View on GitLab',
  changeDiff: 'Reviewed change',
  suggestedFix: 'Suggested fix',
  deleteLines: 'Delete these lines.',
  when: 'When',
  consequence: 'Consequence',
  alsoOnLines: 'Also on these lines',
  suggested: 'Suggested.',
  remediation: 'Rule guidance.',
  toCheck: 'To check.',
  limitation: 'Limitation.',
  noEofNewline: 'No newline at end of file',
  gapsHeading: 'Coverage gaps and unknowns',
  noGaps: 'No coverage gaps or unknown obligations.',
  unknownObligations: 'Unknown obligations',
  requiredTag: 'required',
  unreviewedPaths: 'Excluded or unreviewed paths',
  hiddenInChange: 'Marked generated in this change:',
  hiddenInChangeNote: 'its own content marks it generated; check it by hand',
  openQuestions: 'Open questions',
  unresolvedCandidates: 'Candidates left unresolved by the verifier',
  architectureHeading: 'Architecture',
  baseChecked: 'diff base checked',
  baseNotChecked: 'diff base not checked',
  fixedInHead: 'Fixed on head',
  policyHeading: 'Policy',
  policySource: 'Source',
  policyProposed: 'Proposed on head (not applied)',
  obligationsHeading: 'Obligations',
  evidenceHeading: 'Evidence',
  scopeHeading: 'Reviewed scope',
  advisoryNote: 'Advisory: Sych never approves, requests changes or gates merges.',
  sideOld: 'Base',
  sideNew: 'Head',
  expandLines: (count) => `Show all ${count} lines`,
  collapseLines: 'Collapse extra lines',
}

const RU: ReportStrings = {
  reportTitle: 'Отчёт о ревью',
  revision: 'ред.',
  target: 'Целевая ветка',
  diffBase: 'База сравнения',
  head: 'HEAD',
  branch: 'Ветка',
  stagedHead: 'индекс Git (не закоммичено)',
  worktreeHead: 'рабочее дерево (не закоммичено)',
  openPullRequest: 'открытый пул-реквест',
  closedPullRequest: 'закрытый пул-реквест',
  mergedPullRequest: 'слитый пул-реквест',
  openMergeRequest: 'открытый мерж-реквест',
  closedMergeRequest: 'закрытый мерж-реквест',
  mergedMergeRequest: 'слитый мерж-реквест',
  forkHead: 'голова из форка',
  snapshotExpired: 'Срок хранения исходного кода истёк. Замечания доступны в сохранённом отчёте.',
  costKnown: 'учтено',
  unknownCostCalls: 'с неизвестной стоимостью',
  reusedCalls: 'взято из прошлого запуска',
  notSpent: 'не потрачено повторно',
  modelCalls: 'Вызовы моделей',
  tokensInOut: 'Токены вход / выход',
  engine: 'Движок',
  limitReached: 'Лимит бюджета или размера остановил часть проверки до её завершения.',
  fixFirst: 'Исправить в первую очередь',
  findingsByFile: 'Замечания по файлам',
  noFileAnchor: 'Без привязки к файлу',
  noFindings: 'В отчёте нет замечаний.',
  noFilteredFindings: 'По выбранным фильтрам замечаний нет.',
  filters: 'Фильтры',
  filterSeverity: 'Критичность',
  filterCategory: 'Категория',
  filterFilePlaceholder: 'Поиск по пути к файлу',
  allSeverities: 'Все уровни',
  allCategories: 'Все категории',
  clearFilters: 'Сбросить фильтры',
  copyPromptAll: 'Копировать общий промпт',
  copyPromptOne: 'Копировать промпт',
  copyPatchAll: 'Копировать общий патч',
  copyPatchOne: 'Копировать патч',
  copied: 'Скопировано',
  copyRefused: 'Не удалось скопировать: выделите текст ниже вручную',
  sourceUnavailable: 'Исходный код недоступен',
  openOnGithub: 'Открыть на GitHub',
  openOnGitlab: 'Открыть в GitLab',
  changeDiff: 'Diff изменений',
  suggestedFix: 'Предложенный патч',
  deleteLines: 'Удалить эти строки.',
  when: 'Когда',
  consequence: 'Последствие',
  alsoOnLines: 'Также на этих строках',
  suggested: 'Что сделать.',
  remediation: 'Рекомендация правила.',
  toCheck: 'Как проверить.',
  limitation: 'Ограничение.',
  noEofNewline: 'Нет перевода строки в конце файла',
  gapsHeading: 'Что не проверено',
  noGaps: 'Непроверенных участков и проверок без результата нет.',
  unknownObligations: 'Проверки без результата',
  requiredTag: 'обязательная',
  unreviewedPaths: 'Исключённые и непроверенные пути',
  hiddenInChange: 'Помечено сгенерированным в этом изменении:',
  hiddenInChangeNote: 'файл сам пометил себя сгенерированным; проверьте его вручную',
  openQuestions: 'Открытые вопросы',
  unresolvedCandidates: 'Неподтверждённые замечания',
  architectureHeading: 'Архитектура',
  baseChecked: 'база проверена',
  baseNotChecked: 'база не проверена',
  fixedInHead: 'Исправлено в HEAD',
  policyHeading: 'Правила ревью',
  policySource: 'Источник',
  policyProposed: 'Предложено в HEAD (не применено)',
  obligationsHeading: 'Проверки',
  evidenceHeading: 'Основания для замечаний',
  scopeHeading: 'Область проверки',
  advisoryNote: 'Рекомендательный отчёт: Sych сам не одобряет PR и не блокирует слияние.',
  sideOld: 'Было',
  sideNew: 'Стало',
  expandLines: (count) => `Показать все строки (${count})`,
  collapseLines: 'Свернуть лишние строки',
}

export function strings(lang: Lang = 'en'): ReportStrings {
  return lang === 'ru' ? RU : EN
}
