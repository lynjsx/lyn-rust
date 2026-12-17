vim.filetype.add({ extension = { lynrs = "lynrs" } })
-- LSP 3.17 setup: `lynrs lsp`
vim.api.nvim_create_autocmd("FileType", {
  pattern = "lynrs",
  callback = function()
    vim.lsp.start({ name = "lynrs-lsp", cmd = { "lynrs", "lsp" } })
  end,
})
