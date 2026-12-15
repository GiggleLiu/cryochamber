import { Component, type ErrorInfo, type ReactNode } from 'react'
import { t } from '../lib/i18n'
import { AlertCircle } from './Icon'

export class ErrorBoundary extends Component<
  { children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false }

  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(error, info)
  }

  render() {
    if (this.state.failed) {
      return (
        <div className="empty-state" role="alert">
          <AlertCircle size={40} />
          <h2>{t('app.errorTitle')}</h2>
          <p>{t('app.errorBody')}</p>
          <button type="button" className="btn-primary" onClick={() => window.location.reload()}>
            {t('common.reload')}
          </button>
        </div>
      )
    }
    return this.props.children
  }
}
