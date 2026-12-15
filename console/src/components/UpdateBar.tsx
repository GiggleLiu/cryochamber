import { useAppStore } from '../store/appStore'
import { applyUpdate } from '../lib/swUpdate'
import { useI18n } from '../lib/i18n'

/**
 * "Update available · Reload". Shown only when a newer build's service worker
 * is installed and waiting; the tap hands control to it and the page reloads
 * once (see lib/swUpdate). Floats like the Reconnecting notice so it never
 * reflows the conversation.
 */
export function UpdateBar() {
  const { t } = useI18n()
  const updateAvailable = useAppStore((s) => s.updateAvailable)
  if (!updateAvailable) return null
  return (
    <div className="banner banner-update" role="status">
      {t('app.updateAvailable')}
      <button type="button" className="banner-action" onClick={() => applyUpdate()}>
        {t('common.reload')}
      </button>
    </div>
  )
}
