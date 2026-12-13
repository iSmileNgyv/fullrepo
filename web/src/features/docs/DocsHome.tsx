import { Empty, PageHeader } from '../../components/ui'

export default function DocsHome() {
  return (
    <>
      <PageHeader title="Docs" subtitle="Project pages and reports that people and AI clients keep up to date" />
      <div className="panel"><Empty>Select a page in the tree, or open Project context.</Empty></div>
    </>
  )
}
