import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'

export default function Markdown({ text }: { text: string }) {
  return (
    <div className="md">
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
          a: ({ href, children }) => (
            <a href={href} rel="noopener noreferrer" target={href?.startsWith('http') ? '_blank' : undefined}>
              {children}
            </a>
          ),
          // The UI shows no images; keep the alt text instead.
          img: ({ alt }) => <span className="text-muted">{alt}</span>,
        }}
      >
        {text}
      </ReactMarkdown>
    </div>
  )
}
