import Link from 'next/link'

export default function NotFound() {
  return (
    <main className="mx-auto max-w-md px-5 py-20">
      <h1 className="page-title">Page not found</h1>
      <p className="my-4 text-muted">Check the address or choose another repository.</p>
      <Link href="/">Browse repositories</Link>
    </main>
  )
}
