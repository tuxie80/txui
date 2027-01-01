import { Component } from 'react';
import type { ErrorInfo, ReactNode } from 'react';

interface Props {
  children: ReactNode;
  panelTitle?: string;
  onReset?: () => void;
  inline?: boolean;
}
interface State { error: Error | null; info: string }

/**
 * Top-level (and inline panel/workspace) error boundary — a render/lifecycle
 * exception would otherwise leave the WKWebView showing a frozen, unresponsive
 * tree. When `inline`, `panelTitle`, or `onReset` is provided, it isolates a
 * single panel/workspace with a local "Retry panel" reset button without
 * reloading the entire app.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null, info: '' };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return { error };
  }
  componentDidCatch(error: Error, info: ErrorInfo) {
    this.setState({ error, info: info.componentStack ?? '' });
    // also to the console for devtools
    console.error('Uncaught render error:', error, info);
  }

  private handleReset = () => {
    this.setState({ error: null, info: '' });
    this.props.onReset?.();
  };

  render() {
    if (!this.state.error) return this.props.children;
    const { inline, panelTitle, onReset } = this.props;
    const canRetry = Boolean(inline || panelTitle || onReset);
    const text = `${this.state.error.message}\n\n${this.state.error.stack ?? ''}\n\n${this.state.info}`;
    const heading = panelTitle ? `Something broke in ${panelTitle}` : 'Something broke while rendering';
    return (
      <div
        style={inline
          ? { padding: 16, fontFamily: 'monospace', color: 'var(--text)', overflow: 'auto', flex: 1, minHeight: 0, width: '100%' }
          : { padding: 24, fontFamily: 'monospace', color: 'var(--text)', overflow: 'auto', height: '100vh' }}
      >
        {inline
          ? <h3 style={{ color: 'var(--red)', marginTop: 0 }}>{heading}</h3>
          : <h2 style={{ color: 'var(--red)' }}>{heading}</h2>}
        <p style={{ color: 'var(--text2)' }}>
          {inline
            ? 'This panel hit an exception. Other tabs and connections are unaffected.'
            : 'The UI hit an exception. Copy this and reload:'}
        </p>
        <pre style={{ whiteSpace: 'pre-wrap', background: 'var(--bg2)', padding: 12, borderRadius: 6, userSelect: 'text' }}>{text}</pre>
        <div style={{ display: 'flex', gap: 8 }}>
          {canRetry ? (
            <button className="primary" onClick={this.handleReset}>Retry panel</button>
          ) : (
            <button className="primary" onClick={() => location.reload()}>Reload</button>
          )}
          <button className="toolbar-btn" onClick={() => navigator.clipboard.writeText(text).catch(() => {})}>Copy error</button>
        </div>
      </div>
    );
  }
}
