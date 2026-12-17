defineRouteMeta({
  openAPI: {
    summary: 'Проверить доступность приложения и базы данных',
    responses: {
      200: { description: 'Приложение и база данных доступны' },
      503: { description: 'База данных недоступна' },
    },
  },
})

export default rustBackendHandler
