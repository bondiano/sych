import type { Schemas } from '@/modules/Api'
import type { Lang } from '@/modules/Runs'

export interface LeadCopy {
  localReport: string
  verdict: string
  status: string
  recommendation: string
  recommendationText: Record<Schemas['Recommendation'], string>
  coverage: Record<Schemas['Coverage'], string>
  execution: Record<Schemas['ExecutionOutcome'], string>
  severity: Record<Schemas['Severity'], string>
  headSource: string
  projectReview: string
  projectScope: string
  wholeHead: string
  changeRulesOff: string
  run: string
  cost: string
  noRequiredOpen: string
  retriesExhausted: string
  inputUnavailable: string
  reviewMode: string
  requestedMode: string
  modeReason: string
  skippedChecks: string
  modeLabels: Record<Schemas['ReviewDepthMode'], string>
}

const RU: LeadCopy = {
  localReport: 'Локальный отчёт',
  verdict: 'Вердикт',
  status: 'Статус',
  recommendation: 'Рекомендация',
  recommendationText: {
    ATTENTION_REQUIRED: 'Разберите подтверждённые замечания; начните с самых важных.',
    NEEDS_EVIDENCE: 'Закройте проверки без результата и восстановите недостающие доказательства.',
    NO_BLOCKING_FINDINGS_IN_SCOPE: 'Блокирующих замечаний в проверенной области нет.',
  },
  coverage: {
    COMPLETE_FOR_SCOPE: 'Полное',
    PARTIAL: 'Частичное',
    UNAVAILABLE: 'Недоступно',
  },
  execution: {
    PLAN_EXECUTED: 'План выполнен',
    LIMIT_REACHED: 'Достигнут лимит',
    RETRIES_EXHAUSTED: 'Повторы исчерпаны',
    INPUT_UNAVAILABLE: 'Входные данные недоступны',
  },
  severity: {
    CRITICAL: 'Критическая',
    HIGH: 'Высокая',
    MEDIUM: 'Средняя',
    LOW: 'Низкая',
    INFO: 'Инфо',
  },
  headSource: 'Источник HEAD',
  projectReview: 'Ревью проекта',
  projectScope: 'Охват',
  wholeHead: 'весь HEAD',
  changeRulesOff:
    'правила для изменений (MIG-*, EFFECT-*, TEST-INTEGRITY, TF-CHANGE, K8S-ROLLOUT и .sych/rules.yaml) не применяются',
  run: 'Прогон',
  cost: 'Стоимость',
  noRequiredOpen: 'Обязательных проверок без результата нет.',
  retriesExhausted: 'Повторы исчерпаны: отчёт сохраняет частичный результат.',
  inputUnavailable: 'Содержательная проверка не состоялась: входные данные недоступны.',
  reviewMode: 'Режим ревью',
  requestedMode: 'запрошен',
  modeReason: 'Причина режима',
  skippedChecks: 'Пропущенные проверки',
  modeLabels: {
    fast_static: 'Быстрый статический (fast_static)',
    standard: 'Стандартный (standard)',
    deep_verification: 'Глубокая верификация (deep_verification)',
  },
}

const EN: LeadCopy = {
  localReport: 'Local report',
  verdict: 'Verdict',
  status: 'Status',
  recommendation: 'Recommendation',
  recommendationText: {
    ATTENTION_REQUIRED: 'Address the confirmed findings; start with the most severe.',
    NEEDS_EVIDENCE: 'Close the open checks and restore the missing evidence.',
    NO_BLOCKING_FINDINGS_IN_SCOPE: 'No blocking findings in the reviewed scope.',
  },
  coverage: {
    COMPLETE_FOR_SCOPE: 'Complete',
    PARTIAL: 'Partial',
    UNAVAILABLE: 'Unavailable',
  },
  execution: {
    PLAN_EXECUTED: 'Plan executed',
    LIMIT_REACHED: 'Limit reached',
    RETRIES_EXHAUSTED: 'Retries exhausted',
    INPUT_UNAVAILABLE: 'Input unavailable',
  },
  severity: {
    CRITICAL: 'Critical',
    HIGH: 'High',
    MEDIUM: 'Medium',
    LOW: 'Low',
    INFO: 'Info',
  },
  headSource: 'HEAD source',
  projectReview: 'Project review',
  projectScope: 'Scope',
  wholeHead: 'the whole head',
  changeRulesOff:
    'the rules written for changes (MIG-*, EFFECT-*, TEST-INTEGRITY, TF-CHANGE, K8S-ROLLOUT and .sych/rules.yaml) are not applied',
  run: 'Run',
  cost: 'Cost',
  noRequiredOpen: 'No required checks are without a result.',
  retriesExhausted: 'Retries were exhausted; the report keeps an honest partial result.',
  inputUnavailable: 'Substantive review was impossible: the input was unavailable.',
  reviewMode: 'Review mode',
  requestedMode: 'requested',
  modeReason: 'Mode reason',
  skippedChecks: 'Skipped checks',
  modeLabels: {
    fast_static: 'Fast static (fast_static)',
    standard: 'Standard (standard)',
    deep_verification: 'Deep verification (deep_verification)',
  },
}

export function leadCopy(lang: Lang): LeadCopy {
  return lang === 'ru' ? RU : EN
}
