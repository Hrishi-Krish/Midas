import { render, screen } from '@testing-library/react'
import { {{name}} } from './{{name}}'

test('says that it is loading', () => {
  render(<{{name}} />)
  expect(screen.getByText('Loading…')).toBeDefined()
})
