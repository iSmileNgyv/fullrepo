import { useSearchParams } from 'react-router-dom'
import { LogIn } from 'lucide-react'
import { startLogin } from '../lib/api'
import { btnPrimary } from '../components/ui'
import logo from '../assets/logo.png'

/** Only same-origin absolute paths are allowed as a return target. */
function safeReturn(value: string | null): string {
  if (value && value.startsWith('/') && !value.startsWith('//') && !value.startsWith('/\\')) {
    return value
  }
  return '/'
}

export default function Login() {
  const [params] = useSearchParams()
  const returnTo = safeReturn(params.get('return'))
  return (
    <div className="flex min-h-screen items-center justify-center bg-subtle px-4">
      <div className="w-full max-w-sm rounded-md border border-line bg-canvas p-6 shadow-sm">
        <div className="mb-5 flex items-center gap-2 text-lg font-semibold">
          <img src={logo} alt="FullRepo" className="h-12 w-12 rounded-xl" />
        </div>
        <h1 className="mb-1 text-base font-semibold">Sign in</h1>
        <p className="mb-5 text-sm text-muted">
          Use your ISO account. The same sign-in works across ISO tools.
        </p>
        <button
          type="button"
          className={`${btnPrimary} w-full justify-center py-2`}
          onClick={() => startLogin(returnTo)}
        >
          <LogIn className="h-4 w-4" aria-hidden />
          Sign in with ISO
        </button>
      </div>
    </div>
  )
}
