import { render, screen } from '@testing-library/react'
import { SettingsTab } from './SettingsTab'
import type { ChamberStatus } from '../../api/hubClient'

function status(overrides: Partial<ChamberStatus> = {}): ChamberStatus {
  return {
    running: false,
    agent_running: false,
    session: 1,
    agent: 'opencode',
    config_agent: 'opencode',
    log_tail: '',
    daily_digests: [],
    next_wake: null,
    notes_html: '',
    plan_html: '',
    plan_content: '',
    has_config: false,
    settings_rows: [],
    task: null,
    session_summary: null,
    completed: false,
    completion_summary: null,
    ...overrides,
  }
}

function renderTab(over: Partial<ChamberStatus> = {}) {
  return render(<SettingsTab status={status(over)} />)
}

test('custom config rows show inside Config details while internal plumbing keys stay hidden', () => {
  const { container } = renderTab({
    has_config: true,
    settings_rows: [
      { key: 'agent', value: '"opencode"', kind: 'scalar' },
      { key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' },
      { key: 'max_session_duration', value: '1800', kind: 'scalar' },
      { key: 'provider', value: 'anthropic · env: ANTHROPIC_API_KEY', kind: 'section' },
    ],
  })
  expect(screen.getByText('anthropic · env: ANTHROPIC_API_KEY')).not.toHaveClass('is-mono')
  expect(screen.getByText('1800')).toHaveClass('is-mono')
  expect(screen.getByText('1800')).toHaveClass('is-wrap')
  // `agent` and `watch_dirs` are hidden from read-only rows.
  expect(screen.queryByText('agent')).toBeNull()
  expect(screen.queryByText('"opencode"')).toBeNull()
  expect(screen.queryByText('watch_dirs')).toBeNull()
  expect(screen.queryByText('["messages/inbox"]')).toBeNull()
  // Grouped rows: only the two surviving custom config rows (Worker agent moved to Top Status).
  expect(container.querySelectorAll('.group .row:not(summary)')).toHaveLength(2)
  expect(screen.getByText('Config details').closest('details')).not.toHaveAttribute('open')
  expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
  expect(screen.queryByRole('combobox', { name: 'Voice model' })).toBeNull()
})

test('Config details is omitted completely when cryo.toml only has standard defaults', () => {
  renderTab({
    has_config: true,
    settings_rows: [
      { key: 'agent', value: '"opencode"', kind: 'scalar' },
      { key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' },
      { key: 'max_session_duration', value: '3600', kind: 'scalar' },
    ],
  })
  expect(screen.queryByText('Config details')).toBeNull()
})

test('a config with only the retired polling setting hides it without showing a parse error', () => {
  renderTab({
    has_config: true,
    settings_rows: [{ key: 'zulip_poll_interval', value: '5', kind: 'scalar' }],
  })
  expect(screen.queryByText('Config details')).toBeNull()
  expect(screen.queryByText(/could not parse cryo.toml/)).toBeNull()
})

test('renders read-only Project folders when attached', () => {
  renderTab({
    has_config: true,
    project_dirs: ['/home/user/repo', '  '],
    settings_rows: [{ key: 'agent', value: 'pi', kind: 'scalar' }],
  })
  expect(screen.getByText('Project folders')).toBeInTheDocument()
  expect(screen.getByText('/home/user/repo')).toBeInTheDocument()
})

test('no cryo.toml at all says so', () => {
  renderTab({ has_config: false, settings_rows: [] })
  expect(screen.getByText('No cryo.toml in this chamber.')).toBeInTheDocument()
})

test('a present but unparseable cryo.toml is never echoed back', () => {
  renderTab({ has_config: true, settings_rows: [] })
  expect(screen.getByText('(could not parse cryo.toml — open it on disk)')).toBeInTheDocument()
})
