import { defineConfig } from 'vitepress'

export default defineConfig({
  base: '/cryochamber/',
  title: 'Cryochamber',
  description: 'Share a project. Call an agent. Introduce a project or onboard a collaborator in 10 minutes.',
  lastUpdated: false,
  srcExclude: ['plans/**', 'reports/**', 'superpowers/**', 'src/**', 'README.md'],

  head: [
    ['link', { rel: 'icon', type: 'image/svg+xml', href: '/cryochamber/mark.svg' }],
  ],

  themeConfig: {
    logo: '/mark.svg',
    socialLinks: [
      { icon: 'github', link: 'https://github.com/GiggleLiu/cryochamber' },
    ],
    search: {
      provider: 'local',
      options: {
        locales: {
          zh: {
            translations: {
              button: {
                buttonText: '搜索文档',
                buttonAriaLabel: '搜索文档',
              },
              modal: {
                noResultsText: '未找到相关结果',
                resetButtonTitle: '清除搜索条件',
                footer: {
                  selectText: '选择',
                  navigateText: '切换',
                  closeText: '关闭',
                },
              },
            },
          },
        },
      },
    },
  },

  locales: {
    root: {
      label: 'English',
      lang: 'en',
      themeConfig: {
        nav: [
          { text: 'Guide', link: '/guide/getting-started' },
          { text: 'Deploy', link: '/deploy/self-hosting' },
          { text: 'Reference', link: '/reference/cli' },
          { text: 'Releases', link: 'https://github.com/GiggleLiu/cryochamber/releases' },
        ],
        sidebar: [
          {
            text: 'Guide',
            items: [
              { text: 'Getting started', link: '/guide/getting-started' },
              { text: 'How it works', link: '/guide/how-it-works' },
              { text: 'Voice rooms & agent calls', link: '/guide/voice-and-calls' },
            ],
          },
          {
            text: 'Self-Hosting & Clients',
            items: [
              { text: 'Deploy Cryohub', link: '/deploy/self-hosting' },
              { text: 'Apps & browser', link: '/deploy/apps' },
              { text: 'Sharing & permissions', link: '/deploy/sharing' },
            ],
          },
          {
            text: 'Reference',
            items: [
              { text: 'CLI', link: '/reference/cli' },
              { text: 'Configuration', link: '/reference/configuration' },
            ],
          },
        ],
        outline: { level: [2, 3], label: 'On this page' },
      },
    },

    zh: {
      label: '中文',
      lang: 'zh-CN',
      title: 'Cryochamber',
      description: '分享项目，致电智能体：10 分钟介绍项目或上手协作',
      themeConfig: {
        nav: [
          { text: '指南', link: '/zh/guide/getting-started' },
          { text: '部署', link: '/zh/deploy/self-hosting' },
          { text: '参考', link: '/zh/reference/cli' },
          { text: '下载', link: 'https://github.com/GiggleLiu/cryochamber/releases' },
        ],
        sidebar: [
          {
            text: '使用指南',
            items: [
              { text: '快速开始', link: '/zh/guide/getting-started' },
              { text: '工作原理', link: '/zh/guide/how-it-works' },
              { text: '语音房间与主动来电', link: '/zh/guide/voice-and-calls' },
            ],
          },
          {
            text: '自托管与客户端',
            items: [
              { text: '部署 Cryohub', link: '/zh/deploy/self-hosting' },
              { text: '客户端与浏览器', link: '/zh/deploy/apps' },
              { text: '分享与权限', link: '/zh/deploy/sharing' },
            ],
          },
          {
            text: '参考手册',
            items: [
              { text: 'CLI 参考', link: '/zh/reference/cli' },
              { text: '配置参考', link: '/zh/reference/configuration' },
            ],
          },
        ],
        outline: { level: [2, 3], label: '本页目录' },
        docFooter: { prev: '上一页', next: '下一页' },
        returnToTopLabel: '回到顶部',
        sidebarMenuLabel: '菜单',
        darkModeSwitchLabel: '外观',
        lightModeSwitchTitle: '切换到浅色模式',
        darkModeSwitchTitle: '切换到深色模式',
        langMenuLabel: '切换语言',
      },
    },
  },
})
